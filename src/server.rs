//! HTTP routes mirroring the ipstack API.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

use crate::client_ip;
use crate::error::ApiError;
use crate::fields::Fields;
use crate::lookup::{self, MAX_BULK_IPS, Source};
use crate::tokens;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub lookup: Arc<lookup::Service>,
    pub trusted_proxies: Arc<[IpNet]>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/check", get(check))
        .route("/{ips}", get(lookup_ips))
        .fallback(not_found)
        // Log the path only: the query string carries access keys.
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<Body>| {
                tracing::info_span!("request", method = %request.method(), path = %request.uri().path())
            }),
        )
        .with_state(state)
}

/// Query parameters accepted by ipstack.
#[derive(Debug, Default, Deserialize)]
pub struct Params {
    access_key: Option<String>,
    fields: Option<String>,
    hostname: Option<String>,
    security: Option<String>,
    language: Option<String>,
    callback: Option<String>,
    output: Option<String>,
}

async fn lookup_ips(
    State(state): State<AppState>,
    Path(path): Path<String>,
    Query(params): Query<Params>,
    headers: HeaderMap,
) -> Response {
    let bulk = path.contains(',');
    let ips = parse_ips(&path);
    respond(&state, &params, &headers, ips, bulk).await
}

async fn check(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(params): Query<Params>,
    headers: HeaderMap,
) -> Response {
    let ip = client_ip::resolve(peer.ip(), &headers, &state.trusted_proxies);
    respond(&state, &params, &headers, Ok(vec![ip]), false).await
}

async fn healthz(State(state): State<AppState>) -> Response {
    match sqlx::query("SELECT 1").execute(&state.pool).await {
        Ok(_) => (StatusCode::OK, "ok").into_response(),
        Err(error) => {
            tracing::error!(%error, "health check failed");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
        }
    }
}

async fn not_found() -> Response {
    render(&ApiError::not_found(), None)
}

async fn respond(
    state: &AppState,
    params: &Params,
    headers: &HeaderMap,
    ips: Result<Vec<IpAddr>, ApiError>,
    bulk: bool,
) -> Response {
    let callback = match parse_callback(params.callback.as_deref()) {
        Ok(callback) => callback,
        Err(error) => return render(&error, None),
    };
    match lookup(state, params, headers, ips).await {
        Ok((mut results, source)) => {
            let body = if bulk {
                Value::Array(results)
            } else {
                results.swap_remove(0)
            };
            let mut response = render_value(StatusCode::OK, &body, callback);
            response.headers_mut().insert(
                "x-ripstack-cache",
                HeaderValue::from_static(source.as_str()),
            );
            response
        }
        Err(error) => render(&error, callback),
    }
}

async fn lookup(
    state: &AppState,
    params: &Params,
    headers: &HeaderMap,
    ips: Result<Vec<IpAddr>, ApiError>,
) -> Result<(Vec<Value>, Source), ApiError> {
    // Authenticate first, like ipstack, so unauthenticated callers learn nothing.
    let token = params
        .access_key
        .as_deref()
        .or_else(|| bearer_token(headers))
        .filter(|token| !token.is_empty())
        .ok_or_else(ApiError::missing_access_key)?;
    let client = tokens::authenticate(&state.pool, token)
        .await?
        .ok_or_else(ApiError::invalid_access_key)?;

    if params
        .output
        .as_deref()
        .is_some_and(|output| output != "json")
    {
        return Err(ApiError::xml_unsupported());
    }
    let language = parse_language(params.language.as_deref())?;
    let ips = ips?;
    let fields = Fields::parse(params.fields.as_deref());

    let request = lookup::Request {
        ips: &ips,
        language: &language,
        hostname: is_enabled(params.hostname.as_deref()),
        security: is_enabled(params.security.as_deref()),
        fields: &fields,
    };
    let result = state.lookup.resolve(&request).await?;
    tracing::info!(
        client,
        count = ips.len(),
        cache = result.1.as_str(),
        "lookup"
    );
    Ok(result)
}

fn parse_ips(path: &str) -> Result<Vec<IpAddr>, ApiError> {
    let ips = path
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<IpAddr>()
                .map(|ip| ip.to_canonical())
                .map_err(|_| ApiError::invalid_ip_address())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ips.is_empty() {
        return Err(ApiError::invalid_ip_address());
    }
    if ips.len() > MAX_BULK_IPS {
        return Err(ApiError::too_many_ips(MAX_BULK_IPS));
    }
    Ok(ips)
}

fn parse_language(raw: Option<&str>) -> Result<String, ApiError> {
    let language = raw.unwrap_or("en").trim().to_ascii_lowercase();
    if language.is_empty() {
        return Ok("en".into());
    }
    let is_code = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_lowercase());
    let valid = match language.split_once('-') {
        Some((lang, region)) => is_code(lang) && is_code(region),
        None => is_code(&language),
    };
    if valid {
        Ok(language)
    } else {
        Err(ApiError::invalid_language())
    }
}

fn parse_callback(raw: Option<&str>) -> Result<Option<&str>, ApiError> {
    let Some(callback) = raw.filter(|callback| !callback.is_empty()) else {
        return Ok(None);
    };
    let valid = callback.len() <= 128
        && !callback.starts_with(|c: char| c.is_ascii_digit())
        && callback
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.'));
    if valid {
        Ok(Some(callback))
    } else {
        Err(ApiError::invalid_callback())
    }
}

fn is_enabled(raw: Option<&str>) -> bool {
    matches!(raw, Some("1" | "true"))
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

fn render(error: &ApiError, callback: Option<&str>) -> Response {
    render_value(error.status, &error.body, callback)
}

fn render_value(status: StatusCode, body: &Value, callback: Option<&str>) -> Response {
    let (content_type, text) = match callback {
        Some(callback) => (
            "application/javascript; charset=utf-8",
            format!("{callback}({body})"),
        ),
        None => ("application/json; charset=utf-8", body.to_string()),
    };
    (
        status,
        [
            (CONTENT_TYPE, content_type),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        text,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ips() {
        assert_eq!(
            parse_ips("1.1.1.1").unwrap(),
            vec!["1.1.1.1".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(parse_ips("1.1.1.1, 2001:db8::1,").unwrap().len(), 2);
        assert_eq!(
            parse_ips("::ffff:1.2.3.4").unwrap(),
            vec!["1.2.3.4".parse::<IpAddr>().unwrap()]
        );
        assert!(parse_ips("1.1.1").is_err());
        assert!(parse_ips(",").is_err());
        let many = vec!["1.1.1.1"; MAX_BULK_IPS + 1].join(",");
        assert_eq!(
            parse_ips(&many).unwrap_err().body["error"]["type"],
            "too_many_ips"
        );
    }

    #[test]
    fn parses_languages() {
        assert_eq!(parse_language(None).unwrap(), "en");
        assert_eq!(parse_language(Some("")).unwrap(), "en");
        assert_eq!(parse_language(Some("DE")).unwrap(), "de");
        assert_eq!(parse_language(Some("pt-BR")).unwrap(), "pt-br");
        assert!(parse_language(Some("english")).is_err());
        assert!(parse_language(Some("e1")).is_err());
    }

    #[test]
    fn parses_callbacks() {
        assert_eq!(parse_callback(None).unwrap(), None);
        assert_eq!(parse_callback(Some("cb")).unwrap(), Some("cb"));
        assert_eq!(
            parse_callback(Some("$.ns.cb_1")).unwrap(),
            Some("$.ns.cb_1")
        );
        assert!(parse_callback(Some("1cb")).is_err());
        assert!(parse_callback(Some("alert(1)//")).is_err());
    }
}
