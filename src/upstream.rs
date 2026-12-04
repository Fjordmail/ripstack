//! Client for the real ipstack API.
//!
//! Several IPs are looked up with one bulk request, unless the subscription
//! plan refuses bulk lookups: then they are looked up one by one, a few at a
//! time, and bulk is tried again an hour later (a plan may be upgraded).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::error::ApiError;

/// How long a refusal of bulk lookups is remembered.
const BULK_REFUSAL_MEMORY: Duration = Duration::from_secs(3600);

/// Whether to use ipstack's bulk endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BulkMode {
    /// Use it until the plan refuses it.
    Auto,
    /// Always look up IPs one by one.
    Never,
}

#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub language: &'a str,
    pub hostname: bool,
    pub security: bool,
}

/// The answers ipstack gave, and the error that stopped the others, if any.
/// One-by-one lookups can partly succeed: the answers are worth keeping.
#[derive(Debug, Default)]
pub struct Fetched {
    pub results: HashMap<IpAddr, Value>,
    pub error: Option<Error>,
}

impl From<Result<HashMap<IpAddr, Value>, Error>> for Fetched {
    fn from(result: Result<HashMap<IpAddr, Value>, Error>) -> Self {
        match result {
            Ok(results) => Self {
                results,
                error: None,
            },
            Err(error) => Self {
                results: HashMap::new(),
                error: Some(error),
            },
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// ipstack answered with an error envelope.
    Api(ApiError),
    /// ipstack could not be reached, or answered with something unexpected.
    Unavailable(String),
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    access_key: String,
    bulk: BulkMode,
    /// Until when (Unix seconds) bulk lookups are known to be refused.
    bulk_refused_until: Arc<AtomicI64>,
    /// How many one-by-one lookups run at the same time.
    concurrency: usize,
}

impl Client {
    pub fn new(base_url: &str, access_key: String, timeout: Duration) -> reqwest::Result<Self> {
        crate::install_crypto_provider();

        let http = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(concat!("ripstack/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            access_key,
            bulk: BulkMode::Auto,
            bulk_refused_until: Arc::new(AtomicI64::new(0)),
            concurrency: 4,
        })
    }

    pub fn with_bulk(mut self, bulk: BulkMode) -> Self {
        self.bulk = bulk;
        self
    }

    pub fn with_concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = concurrency.max(1);
        self
    }

    /// Looks up IPs: with one bulk request when the plan allows it, else one
    /// by one. Spends one ipstack credit per IP answered.
    pub async fn lookup(&self, ips: &[IpAddr], options: Options<'_>) -> Fetched {
        if ips.len() > 1 && self.bulk_allowed() {
            match self.request(ips, options).await {
                Err(Error::Api(error)) if is_bulk_refusal(&error) => {
                    tracing::warn!(
                        "the ipstack plan refuses bulk lookups: looking up IPs one by one for the next hour"
                    );
                    self.bulk_refused_until.store(
                        now() + BULK_REFUSAL_MEMORY.as_secs() as i64,
                        Ordering::Relaxed,
                    );
                }
                result => return result.into(),
            }
        }
        self.one_by_one(ips, options).await
    }

    fn bulk_allowed(&self) -> bool {
        self.bulk == BulkMode::Auto && now() >= self.bulk_refused_until.load(Ordering::Relaxed)
    }

    async fn one_by_one(&self, ips: &[IpAddr], options: Options<'_>) -> Fetched {
        let permits = Arc::new(Semaphore::new(self.concurrency));
        let language = options.language.to_owned();
        let mut tasks = JoinSet::new();
        for &ip in ips {
            let client = self.clone();
            let permits = Arc::clone(&permits);
            let language = language.clone();
            let (hostname, security) = (options.hostname, options.security);
            tasks.spawn(async move {
                let _permit = permits.acquire().await.expect("never closed");
                let options = Options {
                    language: &language,
                    hostname,
                    security,
                };
                client.request(&[ip], options).await
            });
        }

        let mut fetched = Fetched::default();
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(results)) => fetched.results.extend(results),
                Ok(Err(error)) => {
                    fetched.error.get_or_insert(error);
                }
                Err(error) => {
                    fetched
                        .error
                        .get_or_insert(Error::Unavailable(format!("lookup task failed: {error}")));
                }
            }
        }
        fetched
    }

    /// One request to ipstack, for one IP or a bulk of several.
    async fn request(
        &self,
        ips: &[IpAddr],
        options: Options<'_>,
    ) -> Result<HashMap<IpAddr, Value>, Error> {
        let path = ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");

        let mut query = vec![
            ("access_key", self.access_key.as_str()),
            ("language", options.language),
        ];
        if options.hostname {
            query.push(("hostname", "1"));
        }
        if options.security {
            query.push(("security", "1"));
        }

        let response = self
            .http
            .get(format!("{}/{path}", self.base_url))
            .query(&query)
            .send()
            .await
            // Strip the URL: it contains our access key.
            .map_err(|error| Error::Unavailable(error.without_url().to_string()))?;

        let status = response.status();
        let body: Value = response
            .json()
            .await
            .map_err(|error| Error::Unavailable(error.without_url().to_string()))?;

        if is_error(&body) {
            // ipstack may answer errors with a 200 status.
            let status = if status.is_success() {
                StatusCode::BAD_GATEWAY
            } else {
                status
            };
            return Err(Error::Api(ApiError::relayed(status, body)));
        }
        if !status.is_success() {
            return Err(Error::Unavailable(format!("unexpected status {status}")));
        }

        let items = match body {
            Value::Array(items) => items,
            object @ Value::Object(_) => vec![object],
            _ => return Err(Error::Unavailable("unexpected response body".into())),
        };

        let mut results = HashMap::with_capacity(items.len());
        for item in items {
            if is_error(&item) {
                return Err(Error::Api(ApiError::relayed(StatusCode::BAD_GATEWAY, item)));
            }
            let ip = item
                .get("ip")
                .and_then(Value::as_str)
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                .map(|ip| ip.to_canonical());
            match ip {
                Some(ip) => {
                    results.insert(ip, item);
                }
                None => tracing::warn!("ipstack returned a result without a valid `ip`"),
            }
        }
        Ok(results)
    }
}

fn is_error(body: &Value) -> bool {
    body.get("success") == Some(&Value::Bool(false)) || body.get("error").is_some()
}

/// ipstack's answer when the plan has no bulk endpoint: code 303,
/// `batch_not_supported_on_plan` (HTTP 403).
fn is_bulk_refusal(error: &ApiError) -> bool {
    error.code() == Some(303)
        || error.body.pointer("/error/type").and_then(Value::as_str)
            == Some("batch_not_supported_on_plan")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn recognises_ipstacks_bulk_refusal() {
        // As ipstack answered on 2026-12-04, with HTTP 403.
        let refusal = ApiError::relayed(
            StatusCode::FORBIDDEN,
            json!({
                "success": false,
                "error": {
                    "code": 303,
                    "type": "batch_not_supported_on_plan",
                    "info": "The Bulk Lookup Endpoint is not supported on the current subscription plan",
                },
            }),
        );
        assert!(is_bulk_refusal(&refusal));
        assert!(!is_bulk_refusal(&ApiError::invalid_access_key()));
    }

    #[test]
    fn bulk_is_tried_again_after_a_while() {
        let client =
            Client::new("http://127.0.0.1:9", "key".into(), Duration::from_secs(1)).unwrap();
        assert!(client.bulk_allowed());
        client
            .bulk_refused_until
            .store(now() + 60, Ordering::Relaxed);
        assert!(!client.bulk_allowed());
        // Shared by clones (each request handler holds one).
        assert!(!client.clone().bulk_allowed());
        client
            .bulk_refused_until
            .store(now() - 1, Ordering::Relaxed);
        assert!(client.bulk_allowed());

        let never = client.with_bulk(BulkMode::Never);
        assert!(!never.bulk_allowed());
    }
}
