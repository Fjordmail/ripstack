//! Client for the real ipstack API.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::Value;

use crate::error::ApiError;

#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub language: &'a str,
    pub hostname: bool,
    pub security: bool,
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
        })
    }

    /// Looks up one or more IPs (a bulk lookup when there are several).
    /// Spends one ipstack credit per IP.
    pub async fn lookup(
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
