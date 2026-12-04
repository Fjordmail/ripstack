//! Cache-first lookups.
//!
//! One cache entry exists per (IP, language). An entry fetched with
//! `hostname=1` or `security=1` also answers requests without them, and a
//! refetch keeps whichever of those modules the entry already had, so the
//! entry only ever grows.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::Value;
use sqlx::PgPool;

use crate::cache::{self, Entry};
use crate::error::ApiError;
use crate::fields::Fields;
use crate::inflight::KeyedLocks;
use crate::upstream;
use crate::{reserved, time_zone};

/// ipstack's bulk endpoint limit.
pub const MAX_BULK_IPS: usize = 50;

#[derive(Debug)]
pub struct Request<'a> {
    /// Requested IPs, in order, duplicates included.
    pub ips: &'a [IpAddr],
    pub language: &'a str,
    pub hostname: bool,
    pub security: bool,
    pub fields: &'a Fields,
}

/// Where the answer came from, reported in the `X-Ripstack-Cache` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Every IP was answered from a fresh cache entry.
    Hit,
    /// At least one IP was fetched from ipstack.
    Miss,
    /// ipstack failed and at least one IP was answered from an expired entry.
    Stale,
    /// Every IP is private or reserved, answered without cache or ipstack.
    Local,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hit => "HIT",
            Self::Miss => "MISS",
            Self::Stale => "STALE",
            Self::Local => "LOCAL",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "HIT" => Some(Self::Hit),
            "MISS" => Some(Self::Miss),
            "STALE" => Some(Self::Stale),
            "LOCAL" => Some(Self::Local),
            _ => None,
        }
    }
}

pub struct Service {
    pool: PgPool,
    upstream: upstream::Client,
    ttl: Duration,
    serve_stale: bool,
    inflight: KeyedLocks,
}

impl Service {
    pub fn new(
        pool: PgPool,
        upstream: upstream::Client,
        ttl: Duration,
        serve_stale: bool,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            pool,
            upstream,
            ttl,
            serve_stale,
            inflight: KeyedLocks::default(),
        })
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    pub async fn resolve(&self, request: &Request<'_>) -> Result<(Vec<Value>, Source), ApiError> {
        // Deduplicate, keeping the caller's order.
        let mut seen = std::collections::HashSet::with_capacity(request.ips.len());
        let (local, unique): (Vec<IpAddr>, Vec<IpAddr>) = request
            .ips
            .iter()
            .copied()
            .filter(|ip| seen.insert(*ip))
            .partition(|ip| reserved::is_reserved(*ip));

        let mut answers: HashMap<IpAddr, Value> = HashMap::with_capacity(seen.len());
        // Private and reserved addresses never reach the cache or ipstack.
        for ip in local {
            answers.insert(ip, reserved::answer(ip, request.hostname, request.security));
        }
        if unique.is_empty() {
            return Ok((self.finish(request, &answers), Source::Local));
        }

        let mut cached = cache::get_many(&self.pool, &unique, request.language).await?;
        let fresh_after = time::OffsetDateTime::now_utc() - self.ttl;
        let usable = |entry: &Entry| {
            entry.fetched_at >= fresh_after
                && (!request.hostname || entry.has_hostname)
                && (!request.security || entry.has_security)
        };
        let covers = |entry: &Entry| {
            (!request.hostname || entry.has_hostname) && (!request.security || entry.has_security)
        };

        let mut misses = Vec::new();
        for ip in &unique {
            match cached.get(ip) {
                Some(entry) if usable(entry) => {
                    answers.insert(*ip, entry.response.clone());
                }
                _ => misses.push(*ip),
            }
        }

        // Held until the fetched answers are cached, so concurrent requests
        // for the same IPs wait for them instead of calling ipstack again.
        let _guards = if misses.is_empty() {
            Vec::new()
        } else {
            let guards = self.inflight.lock_all(request.language, &misses).await;
            // Another request may have cached some of them while we waited.
            let rechecked = cache::get_many(&self.pool, &misses, request.language).await?;
            misses.retain(|ip| match rechecked.get(ip) {
                Some(entry) if usable(entry) => {
                    answers.insert(*ip, entry.response.clone());
                    false
                }
                _ => true,
            });
            cached.extend(rechecked);
            guards
        };

        let mut source = Source::Hit;
        if !misses.is_empty() {
            // Keep the modules existing entries already have.
            let hostname = request.hostname
                || misses
                    .iter()
                    .any(|ip| cached.get(ip).is_some_and(|e| e.has_hostname));
            let security = request.security
                || misses
                    .iter()
                    .any(|ip| cached.get(ip).is_some_and(|e| e.has_security));
            let options = upstream::Options {
                language: request.language,
                hostname,
                security,
            };

            let fetched = self.upstream.lookup(&misses, options).await;
            // Cache every answer, even when others failed: their credits are spent.
            for ip in &misses {
                if let Some(response) = fetched.results.get(ip) {
                    cache::put(
                        &self.pool,
                        *ip,
                        request.language,
                        hostname,
                        security,
                        response,
                    )
                    .await?;
                    answers.insert(*ip, response.clone());
                }
            }
            let missing: Vec<IpAddr> = misses
                .iter()
                .copied()
                .filter(|ip| !answers.contains_key(ip))
                .collect();
            if missing.len() < misses.len() {
                source = Source::Miss;
                tracing::info!(count = misses.len() - missing.len(), "fetched from ipstack");
            }
            if !missing.is_empty() {
                let error = match fetched.error {
                    Some(upstream::Error::Api(error)) => {
                        tracing::error!(body = %error.body, "ipstack returned an error");
                        // Our own ipstack key being rejected is not the client's fault.
                        match error.code() {
                            Some(101 | 102 | 107) => ApiError::upstream_misconfigured(),
                            _ => error,
                        }
                    }
                    Some(upstream::Error::Unavailable(reason)) => {
                        tracing::error!(reason, "ipstack is unavailable");
                        ApiError::upstream_unavailable()
                    }
                    None => {
                        tracing::error!(?missing, "ipstack did not return a result for these IPs");
                        ApiError::upstream_unavailable()
                    }
                };
                if !self.serve_stale || is_client_error(&error) {
                    return Err(error);
                }
                for ip in &missing {
                    match cached.get(ip) {
                        Some(entry) if covers(entry) => {
                            answers.insert(*ip, entry.response.clone());
                        }
                        _ => return Err(error),
                    }
                }
                source = Source::Stale;
                tracing::warn!(count = missing.len(), "served stale entries");
            }
        }

        Ok((self.finish(request, &answers), source))
    }

    /// The answers in request order, shaped for the request: modules it did
    /// not ask for removed, current time recomputed, `fields` applied.
    fn finish(&self, request: &Request<'_>, answers: &HashMap<IpAddr, Value>) -> Vec<Value> {
        let now = jiff::Timestamp::now();
        request
            .ips
            .iter()
            .map(|ip| {
                let mut value = answers[ip].clone();
                if let Some(object) = value.as_object_mut() {
                    if !request.hostname {
                        object.remove("hostname");
                    }
                    if !request.security {
                        object.remove("security");
                    }
                }
                time_zone::refresh(&mut value, now);
                request.fields.apply(value)
            })
            .collect()
    }
}

/// Errors caused by the request itself rather than ipstack's availability,
/// which stale data would only hide.
fn is_client_error(error: &ApiError) -> bool {
    error.status == StatusCode::BAD_REQUEST || error.status == StatusCode::UNPROCESSABLE_ENTITY
}
