//! Client for a ripstack server, used by the `lookup` and `check` commands.

use std::net::IpAddr;
use std::time::Duration;

use anyhow::{Context, bail};
use reqwest::header::AUTHORIZATION;
use serde_json::Value;

use crate::lookup::{MAX_BULK_IPS, Source};

/// Options mirroring ipstack's query parameters.
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub fields: Option<String>,
    pub hostname: bool,
    pub security: bool,
    pub language: Option<String>,
}

/// A successful answer.
#[derive(Debug)]
pub struct Answer {
    /// An object for one IP, an array for several.
    pub body: Value,
    /// The `X-Ripstack-Cache` header (across every request for bulk lookups).
    pub cache: Option<Source>,
}

pub struct Client {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

impl Client {
    pub fn new(base_url: &str, token: String, timeout: Duration) -> anyhow::Result<Self> {
        crate::install_crypto_provider();
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(concat!("ripstack/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// Looks up IPs: an object for one IP, an array (in order) for several.
    /// Lists longer than the server's bulk limit are split into several requests.
    pub async fn lookup(&self, ips: &[IpAddr], query: &Query) -> anyhow::Result<Answer> {
        let [ip] = ips else {
            let mut results = Vec::with_capacity(ips.len());
            let mut cache = None;
            for chunk in ips.chunks(MAX_BULK_IPS) {
                let path = chunk
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let answer = self.get(&path, query).await?;
                // A chunk of one IP is answered with an object.
                match answer.body {
                    Value::Array(items) => results.extend(items),
                    object => results.push(object),
                }
                cache = combine(cache, answer.cache);
            }
            return Ok(Answer {
                body: Value::Array(results),
                cache,
            });
        };
        self.get(&ip.to_string(), query).await
    }

    /// Looks up the IP this machine reaches the server from.
    pub async fn check(&self, query: &Query) -> anyhow::Result<Answer> {
        self.get("check", query).await
    }

    async fn get(&self, path: &str, query: &Query) -> anyhow::Result<Answer> {
        let mut params = Vec::new();
        if let Some(fields) = &query.fields {
            params.push(("fields", fields.as_str()));
        }
        if query.hostname {
            params.push(("hostname", "1"));
        }
        if query.security {
            params.push(("security", "1"));
        }
        if let Some(language) = &query.language {
            params.push(("language", language.as_str()));
        }

        let url = format!("{}/{path}", self.base_url);
        // The token goes in a header, not the URL, to stay out of access logs.
        let response = self
            .http
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.token))
            .query(&params)
            .send()
            .await
            .with_context(|| format!("could not reach ripstack at {}", self.base_url))?;

        let status = response.status();
        let cache = response
            .headers()
            .get("x-ripstack-cache")
            .and_then(|value| value.to_str().ok())
            .and_then(Source::parse);
        let body: Value = response
            .json()
            .await
            .with_context(|| format!("ripstack answered {status} with a body that is not JSON"))?;

        if let Some(error) = body.get("error") {
            let kind = error
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let info = error
                .get("info")
                .and_then(Value::as_str)
                .unwrap_or_default();
            bail!("ripstack answered {status}: {kind}: {info}");
        }
        if !status.is_success() {
            bail!("ripstack answered {status}");
        }
        Ok(Answer { body, cache })
    }
}

/// The overall source of several answers: any `STALE` wins, then any `MISS`,
/// then any `HIT`; `LOCAL` only when every answer was local.
fn combine(a: Option<Source>, b: Option<Source>) -> Option<Source> {
    let rank = |source: Option<Source>| match source {
        None => 0,
        Some(Source::Local) => 1,
        Some(Source::Hit) => 2,
        Some(Source::Miss) => 3,
        Some(Source::Stale) => 4,
    };
    if rank(a) >= rank(b) { a } else { b }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combines_sources() {
        use Source::*;
        assert_eq!(combine(None, Some(Hit)), Some(Hit));
        assert_eq!(combine(Some(Hit), Some(Hit)), Some(Hit));
        assert_eq!(combine(Some(Hit), Some(Miss)), Some(Miss));
        assert_eq!(combine(Some(Stale), Some(Miss)), Some(Stale));
        assert_eq!(combine(Some(Miss), Some(Stale)), Some(Stale));
        assert_eq!(combine(Some(Local), Some(Local)), Some(Local));
        assert_eq!(combine(Some(Local), Some(Hit)), Some(Hit));
        assert_eq!(combine(Some(Miss), Some(Local)), Some(Miss));
    }
}
