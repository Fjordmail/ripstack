//! Shared test setup: the app with real PostgreSQL and a mocked ipstack.

#![allow(dead_code)] // Each test file uses a different part.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::connect_info::MockConnectInfo;
use ripstack::server::{AppState, router};
use ripstack::{lookup, tokens, upstream};
use serde_json::{Value, json};
use sqlx::PgPool;
use wiremock::{MockServer, ResponseTemplate};

pub const UPSTREAM_KEY: &str = "upstream-secret";

pub struct Harness {
    pub app: Router,
    pub pool: PgPool,
    pub upstream: MockServer,
    pub token: String,
}

pub async fn harness(pool: PgPool, ttl: Duration, serve_stale: bool) -> Harness {
    let upstream = MockServer::start().await;
    let client =
        upstream::Client::new(&upstream.uri(), UPSTREAM_KEY.into(), Duration::from_secs(5))
            .unwrap();
    let state = AppState {
        pool: pool.clone(),
        lookup: Arc::new(lookup::Service::new(pool.clone(), client, ttl, serve_stale).unwrap()),
        trusted_proxies: vec!["10.0.0.0/8".parse().unwrap()].into(),
    };
    let app = router(state).layer(MockConnectInfo(SocketAddr::from(([10, 1, 2, 3], 40000))));
    let token = tokens::create(&pool, "test-client").await.unwrap();
    Harness {
        app,
        pool,
        upstream,
        token,
    }
}

pub fn geo(ip: &str) -> Value {
    json!({
        "ip": ip,
        "type": if ip.contains(':') { "ipv6" } else { "ipv4" },
        "continent_code": "NA",
        "country_code": "US",
        "city": "Los Angeles",
        "latitude": 34.0453,
        "location": { "capital": "Washington D.C.", "is_eu": false },
        "time_zone": {
            "id": "America/Los_Angeles",
            "current_time": "2018-03-29T07:35:08-07:00",
            "gmt_offset": -25200,
            "code": "PDT",
            "is_daylight_saving": true,
        },
    })
}

pub fn with_security(mut value: Value) -> Value {
    value["security"] = json!({ "is_proxy": false, "threat_level": "low" });
    value
}

/// A slow ipstack that records every IP it is asked for.
pub struct Recorder(pub Arc<std::sync::Mutex<Vec<String>>>);

impl wiremock::Respond for Recorder {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let ips: Vec<String> = request
            .url
            .path()
            .trim_start_matches('/')
            .split(',')
            .map(str::to_owned)
            .collect();
        self.0.lock().unwrap().extend(ips.iter().cloned());
        let body = match ips.as_slice() {
            [ip] => geo(ip),
            ips => Value::Array(ips.iter().map(|ip| geo(ip)).collect()),
        };
        ResponseTemplate::new(200)
            .set_body_json(body)
            .set_delay(Duration::from_millis(200))
    }
}
