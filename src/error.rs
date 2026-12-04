//! Errors returned to clients, using ipstack's error envelope:
//! `{"success": false, "error": {"code": …, "type": "…", "info": "…"}}`.

use axum::http::StatusCode;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub body: Value,
}

impl ApiError {
    pub fn new(status: StatusCode, code: i64, kind: &str, info: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({
                "success": false,
                "error": { "code": code, "type": kind, "info": info.into() },
            }),
        }
    }

    /// An error body received from ipstack, relayed as-is.
    pub fn relayed(status: StatusCode, body: Value) -> Self {
        Self { status, body }
    }

    /// The ipstack error code in the body, if any.
    pub fn code(&self) -> Option<i64> {
        self.body.pointer("/error/code").and_then(Value::as_i64)
    }

    pub fn missing_access_key() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            101,
            "missing_access_key",
            "You have not supplied an API Access Key. [Required format: access_key=YOUR_ACCESS_KEY]",
        )
    }

    pub fn invalid_access_key() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            101,
            "invalid_access_key",
            "You have not supplied a valid API Access Key.",
        )
    }

    pub fn not_found() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            404,
            "404_not_found",
            "404 - The requested resource could not be found.",
        )
    }

    pub fn invalid_ip_address() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            106,
            "invalid_ip_address",
            "The IP Address supplied is invalid.",
        )
    }

    pub fn too_many_ips(max: usize) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            302,
            "too_many_ips",
            format!("Too many IPs have been specified for the Bulk Lookup Endpoint. (max. {max})"),
        )
    }

    pub fn invalid_language() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            0,
            "invalid_language",
            "The language parameter must be a language code such as `en` or `pt-br`.",
        )
    }

    pub fn invalid_callback() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            0,
            "invalid_callback",
            "The callback parameter must be a valid JavaScript identifier.",
        )
    }

    pub fn xml_unsupported() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            105,
            "function_access_restricted",
            "XML output is not supported by this service; use JSON.",
        )
    }

    pub fn upstream_unavailable() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            0,
            "upstream_unavailable",
            "The upstream ipstack API could not be reached.",
        )
    }

    pub fn upstream_misconfigured() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            0,
            "upstream_misconfigured",
            "The upstream ipstack API rejected this service's credentials.",
        )
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            0,
            "internal_error",
            "An error has occurred.",
        )
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database error");
        Self::internal()
    }
}
