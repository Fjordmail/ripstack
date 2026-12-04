//! End-to-end tests: real PostgreSQL (via `sqlx::test`, which needs
//! `DATABASE_URL`) and a mocked ipstack.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, Recorder, UPSTREAM_KEY, geo, harness, with_security};
use http_body_util::BodyExt;
use ripstack::tokens;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, ResponseTemplate};

async fn get(app: &Router, uri: &str) -> (StatusCode, Option<String>, Value) {
    get_with(app, Request::get(uri)).await
}

async fn get_with(
    app: &Router,
    request: axum::http::request::Builder,
) -> (StatusCode, Option<String>, Value) {
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let cache = response
        .headers()
        .get("x-ripstack-cache")
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cache, body)
}

#[sqlx::test]
async fn rejects_missing_and_invalid_tokens(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;

    let (status, _, body) = get(&h.app, "/1.1.1.1").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["type"], "missing_access_key");

    let (status, _, body) = get(&h.app, "/1.1.1.1?access_key=rps_nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["type"], "invalid_access_key");

    tokens::revoke(&h.pool, "test-client").await.unwrap();
    let (status, _, _) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn caches_lookups_across_fields(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(path("/134.201.250.155"))
        .and(query_param("access_key", UPSTREAM_KEY))
        .and(query_param("language", "en"))
        .and(query_param_is_missing("fields"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("134.201.250.155")))
        .expect(1)
        .mount(&h.upstream)
        .await;

    let (status, cache, body) =
        get(&h.app, &format!("/134.201.250.155?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("MISS"));
    assert_eq!(body["city"], "Los Angeles");
    // current_time is recomputed, not the one ipstack sent.
    assert_ne!(
        body["time_zone"]["current_time"],
        "2018-03-29T07:35:08-07:00"
    );

    // Different `fields`, same cache entry: no new upstream call.
    let (status, cache, body) = get(
        &h.app,
        &format!(
            "/134.201.250.155?access_key={}&fields=country_code,location.capital",
            h.token
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("HIT"));
    assert_eq!(
        body,
        json!({ "country_code": "US", "location": { "capital": "Washington D.C." } })
    );

    // The bearer header works as well as access_key.
    let (status, cache, _) = get_with(
        &h.app,
        Request::get("/134.201.250.155").header("authorization", format!("Bearer {}", h.token)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("HIT"));
}

#[sqlx::test]
async fn languages_are_cached_separately(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    for language in ["en", "de"] {
        Mock::given(method("GET"))
            .and(path("/1.1.1.1"))
            .and(query_param("language", language))
            .respond_with(ResponseTemplate::new(200).set_body_json(geo("1.1.1.1")))
            .expect(1)
            .mount(&h.upstream)
            .await;
    }

    for uri in [
        "/1.1.1.1",
        "/1.1.1.1?language=DE",
        "/1.1.1.1?language=de",
        "/1.1.1.1?language=en",
    ] {
        let separator = if uri.contains('?') { '&' } else { '?' };
        let (status, _, _) = get(&h.app, &format!("{uri}{separator}access_key={}", h.token)).await;
        assert_eq!(status, StatusCode::OK);
    }
}

#[sqlx::test]
async fn bulk_only_fetches_missing_ips(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(path("/1.1.1.1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("1.1.1.1")))
        .expect(1)
        .mount(&h.upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/8.8.8.8,2606:4700:4700::1111"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([geo("2606:4700:4700::1111"), geo("8.8.8.8")])),
        )
        .expect(1)
        .mount(&h.upstream)
        .await;

    let (_, cache, _) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(cache.as_deref(), Some("MISS"));

    let (status, cache, body) = get(
        &h.app,
        &format!(
            "/8.8.8.8,1.1.1.1,2606:4700:4700:0::1111,8.8.8.8?access_key={}&fields=ip",
            h.token
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("MISS"));
    assert_eq!(
        body,
        json!([{ "ip": "8.8.8.8" }, { "ip": "1.1.1.1" }, { "ip": "2606:4700:4700::1111" }, { "ip": "8.8.8.8" }])
    );

    let (_, cache, body) = get(
        &h.app,
        &format!("/1.1.1.1,8.8.8.8?access_key={}&fields=ip", h.token),
    )
    .await;
    assert_eq!(cache.as_deref(), Some("HIT"));
    assert_eq!(body, json!([{ "ip": "1.1.1.1" }, { "ip": "8.8.8.8" }]));
}

#[sqlx::test]
async fn security_entries_serve_plain_requests_and_stay_sticky(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(path("/1.1.1.1"))
        .and(query_param("security", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(with_security(geo("1.1.1.1"))))
        .expect(1)
        .mount(&h.upstream)
        .await;

    let (_, cache, body) = get(
        &h.app,
        &format!("/1.1.1.1?access_key={}&security=1", h.token),
    )
    .await;
    assert_eq!(cache.as_deref(), Some("MISS"));
    assert_eq!(body["security"]["threat_level"], "low");

    // Answered from the security entry, without the security module.
    let (_, cache, body) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(cache.as_deref(), Some("HIT"));
    assert!(body.get("security").is_none());
}

#[sqlx::test]
async fn plain_entries_are_upgraded_for_security_requests(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(path("/1.1.1.1"))
        .and(query_param_is_missing("security"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("1.1.1.1")))
        .expect(1)
        .mount(&h.upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/1.1.1.1"))
        .and(query_param("security", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(with_security(geo("1.1.1.1"))))
        .expect(1)
        .mount(&h.upstream)
        .await;

    let (_, cache, _) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(cache.as_deref(), Some("MISS"));
    let (_, cache, body) = get(
        &h.app,
        &format!("/1.1.1.1?access_key={}&security=1", h.token),
    )
    .await;
    assert_eq!(cache.as_deref(), Some("MISS"));
    assert_eq!(body["security"]["is_proxy"], false);
    let (_, cache, _) = get(
        &h.app,
        &format!("/1.1.1.1?access_key={}&security=1", h.token),
    )
    .await;
    assert_eq!(cache.as_deref(), Some("HIT"));
}

#[sqlx::test]
async fn serves_stale_entries_when_ipstack_fails(pool: PgPool) {
    // TTL of zero: every entry is expired as soon as it is written.
    let h = harness(pool, Duration::ZERO, true).await;
    Mock::given(method("GET"))
        .and(path("/1.1.1.1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("1.1.1.1")))
        .up_to_n_times(1)
        .mount(&h.upstream)
        .await;
    let quota = json!({
        "success": false,
        "error": { "code": 104, "type": "usage_limit_reached", "info": "Your monthly usage limit has been reached." },
    });
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(quota.clone()))
        .mount(&h.upstream)
        .await;

    let (_, cache, _) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(cache.as_deref(), Some("MISS"));

    let (status, cache, body) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("STALE"));
    assert_eq!(body["ip"], "1.1.1.1");

    // Nothing cached for this one: the upstream error is relayed.
    let (status, _, body) = get(&h.app, &format!("/9.9.9.9?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body, quota);
}

#[sqlx::test]
async fn hides_upstream_credential_errors(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "success": false,
            "error": { "code": 101, "type": "invalid_access_key", "info": "…" },
        })))
        .mount(&h.upstream)
        .await;

    let (status, _, body) = get(&h.app, &format!("/1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["type"], "upstream_misconfigured");
}

#[sqlx::test]
async fn check_uses_the_requester_ip(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(path("/81.2.69.142"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("81.2.69.142")))
        .expect(1)
        .mount(&h.upstream)
        .await;

    // The mock peer (10.1.2.3) is a trusted proxy, so X-Forwarded-For is used.
    let (status, _, body) = get_with(
        &h.app,
        Request::get(format!("/check?access_key={}", h.token))
            .header("x-forwarded-for", "81.2.69.142, 10.0.0.7"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ip"], "81.2.69.142");
}

#[sqlx::test]
async fn validates_requests(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    let cases = [
        ("/not-an-ip", StatusCode::BAD_REQUEST, "invalid_ip_address"),
        (
            "/1.1.1.1?language=english",
            StatusCode::BAD_REQUEST,
            "invalid_language",
        ),
        (
            "/1.1.1.1?output=xml",
            StatusCode::FORBIDDEN,
            "function_access_restricted",
        ),
        (
            "/1.1.1.1?callback=alert(1)",
            StatusCode::BAD_REQUEST,
            "invalid_callback",
        ),
        ("/a/b", StatusCode::NOT_FOUND, "404_not_found"),
    ];
    for (uri, expected_status, expected_type) in cases {
        let separator = if uri.contains('?') { '&' } else { '?' };
        let (status, _, body) =
            get(&h.app, &format!("{uri}{separator}access_key={}", h.token)).await;
        assert_eq!(status, expected_status, "{uri}");
        assert_eq!(body["error"]["type"], expected_type, "{uri}");
    }
}

#[sqlx::test]
async fn wraps_jsonp_callbacks(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("1.1.1.1")))
        .mount(&h.upstream)
        .await;

    let response = h
        .app
        .clone()
        .oneshot(
            Request::get(format!(
                "/1.1.1.1?access_key={}&callback=cb&fields=ip",
                h.token
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.headers()["content-type"],
        "application/javascript; charset=utf-8"
    );
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], br#"cb({"ip":"1.1.1.1"})"#);
}

#[sqlx::test]
async fn health_check(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    let (status, _, _) = get(&h.app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
}

async fn concurrently(h: &Harness, uris: Vec<String>) -> Vec<(StatusCode, Option<String>, Value)> {
    let mut tasks = tokio::task::JoinSet::new();
    for uri in uris {
        let app = h.app.clone();
        tasks.spawn(async move { get(&app, &uri).await });
    }
    let mut results = Vec::new();
    while let Some(result) = tasks.join_next().await {
        results.push(result.unwrap());
    }
    results
}

#[sqlx::test]
async fn concurrent_requests_share_one_upstream_call(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder(Arc::clone(&requested)))
        .mount(&h.upstream)
        .await;

    let uris = (0..20)
        .map(|_| format!("/1.1.1.1?access_key={}", h.token))
        .collect();
    let results = concurrently(&h, uris).await;

    for (status, _, body) in &results {
        assert_eq!(*status, StatusCode::OK);
        assert_eq!(body["ip"], "1.1.1.1");
    }
    let misses = results
        .iter()
        .filter(|(_, cache, _)| cache.as_deref() == Some("MISS"))
        .count();
    assert_eq!(misses, 1);
    assert_eq!(*requested.lock().unwrap(), ["1.1.1.1"]);
}

#[sqlx::test]
async fn concurrent_overlapping_bulk_requests_fetch_each_ip_once(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder(Arc::clone(&requested)))
        .mount(&h.upstream)
        .await;

    let sets = [
        "1.1.1.1,2.2.2.2",
        "2.2.2.2,3.3.3.3",
        "3.3.3.3,1.1.1.1",
        "3.3.3.3",
    ];
    let uris = (0..5)
        .flat_map(|_| sets)
        .map(|set| format!("/{set}?access_key={}&fields=ip", h.token))
        .collect();
    let results = tokio::time::timeout(Duration::from_secs(10), concurrently(&h, uris))
        .await
        .expect("requests deadlocked");

    for (status, _, body) in &results {
        assert_eq!(*status, StatusCode::OK, "{body}");
    }
    let mut requested = requested.lock().unwrap().clone();
    requested.sort();
    assert_eq!(requested, ["1.1.1.1", "2.2.2.2", "3.3.3.3"]);
}

#[sqlx::test]
async fn reserved_ips_never_reach_ipstack_or_the_cache(pool: PgPool) {
    let h = harness(pool.clone(), Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(path("/1.1.1.1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(geo("1.1.1.1")))
        .expect(1)
        .mount(&h.upstream)
        .await;

    // Mixed with a public IP: only that one goes to ipstack.
    let (status, cache, body) = get(
        &h.app,
        &format!(
            "/10.0.0.1,1.1.1.1,::1,192.168.1.1?access_key={}&fields=ip,country_code,latitude",
            h.token
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("MISS"));
    assert_eq!(
        body,
        json!([
            { "ip": "10.0.0.1", "country_code": null, "latitude": 0.0 },
            { "ip": "1.1.1.1", "country_code": "US", "latitude": 34.0453 },
            { "ip": "::1", "country_code": null, "latitude": 0.0 },
            { "ip": "192.168.1.1", "country_code": null, "latitude": 0.0 },
        ])
    );

    // Only reserved IPs: answered locally, nothing cached.
    let (status, cache, body) = get(&h.app, &format!("/fe80::1?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("LOCAL"));
    assert_eq!(body["type"], "ipv6");
    assert_eq!(body["location"]["country_flag"], Value::Null);
    assert!(body.get("hostname").is_none() && body.get("security").is_none());

    let cached: Vec<String> = sqlx::query_scalar("SELECT ip FROM ip_cache")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(cached, ["1.1.1.1"]);

    // The requested modules are there, as nulls.
    let (_, _, body) = get(
        &h.app,
        &format!("/10.0.0.1?access_key={}&hostname=1&security=1", h.token),
    )
    .await;
    assert_eq!(body["hostname"], Value::Null);
    assert_eq!(body["security"]["is_tor"], Value::Null);
}

#[sqlx::test]
async fn check_from_a_private_address_is_answered_locally(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&h.upstream)
        .await;

    // Behind a trusted proxy, from a client on the internal network.
    let (status, cache, body) = get_with(
        &h.app,
        Request::get(format!("/check?access_key={}&fields=ip,type", h.token))
            .header("x-forwarded-for", "172.20.1.5"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("LOCAL"));
    assert_eq!(body, json!({ "ip": "172.20.1.5", "type": "ipv4" }));
}

/// What ipstack answers (HTTP 403) when the plan has no bulk endpoint.
fn bulk_refusal() -> ResponseTemplate {
    ResponseTemplate::new(403).set_body_json(json!({
        "success": false,
        "error": {
            "code": 303,
            "type": "batch_not_supported_on_plan",
            "info": "The Bulk Lookup Endpoint is not supported on the current subscription plan",
        },
    }))
}

#[sqlx::test]
async fn looks_up_one_by_one_when_the_plan_refuses_bulk(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    // Refused once, then not tried again (checked when the mock server drops).
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(","))
        .respond_with(bulk_refusal())
        .expect(1)
        .mount(&h.upstream)
        .await;
    let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder(Arc::clone(&requested)))
        .mount(&h.upstream)
        .await;

    let (status, cache, body) = get(
        &h.app,
        &format!("/8.8.8.8,1.1.1.1,9.9.9.9?access_key={}&fields=ip", h.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cache.as_deref(), Some("MISS"));
    assert_eq!(
        body,
        json!([{ "ip": "8.8.8.8" }, { "ip": "1.1.1.1" }, { "ip": "9.9.9.9" }])
    );

    // The refusal is remembered: straight to one by one.
    let (status, _, body) = get(
        &h.app,
        &format!("/8.8.4.4,1.0.0.1?access_key={}&fields=ip", h.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!([{ "ip": "8.8.4.4" }, { "ip": "1.0.0.1" }]));

    let mut requested = requested.lock().unwrap().clone();
    requested.sort();
    assert_eq!(
        requested,
        ["1.0.0.1", "1.1.1.1", "8.8.4.4", "8.8.8.8", "9.9.9.9"]
    );
}

#[sqlx::test]
async fn keeps_the_answers_of_a_partly_failed_lookup(pool: PgPool) {
    let h = harness(pool.clone(), Duration::from_secs(3600), true).await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(","))
        .respond_with(bulk_refusal())
        .mount(&h.upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/9.9.9.9"))
        .respond_with(ResponseTemplate::new(500).set_body_string("upstream trouble"))
        .with_priority(1)
        .mount(&h.upstream)
        .await;
    let requested = Arc::new(std::sync::Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder(Arc::clone(&requested)))
        .mount(&h.upstream)
        .await;

    // 9.9.9.9 fails and has no stale entry: the request fails...
    let (status, _, body) = get(
        &h.app,
        &format!("/8.8.8.8,1.1.1.1,9.9.9.9?access_key={}", h.token),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"]["type"], "upstream_unavailable");

    // ...but the two credits spent on the others are not lost.
    let mut cached: Vec<String> = sqlx::query_scalar("SELECT ip FROM ip_cache")
        .fetch_all(&pool)
        .await
        .unwrap();
    cached.sort();
    assert_eq!(cached, ["1.1.1.1", "8.8.8.8"]);
    let (status, cache, _) = get(&h.app, &format!("/8.8.8.8,1.1.1.1?access_key={}", h.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("HIT"));
    assert_eq!(requested.lock().unwrap().len(), 2);
}
