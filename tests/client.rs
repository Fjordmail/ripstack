//! The `lookup` and `check` commands, run as the real binary against a
//! running server (real PostgreSQL via `sqlx::test`, mocked ipstack).

mod common;

use std::process::Output;
use std::sync::{Arc, Mutex};

use common::{Harness, Recorder, harness};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use wiremock::Mock;
use wiremock::matchers::method;

/// Serves the app on a random local port, returns its URL.
async fn serve(h: &Harness) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = h.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// Runs the `ripstack` binary as a client: no database, URL and token from the environment.
async fn ripstack(url: &str, token: &str, args: &[&str]) -> Output {
    let config = ConfigDir::new();
    run(
        &config,
        &[("RIPSTACK_URL", url), ("RIPSTACK_TOKEN", token)],
        args,
    )
    .await
}

/// Runs the `ripstack` binary with only `env` set among its client settings,
/// and `config` as XDG_CONFIG_HOME (never the real one).
async fn run(config: &ConfigDir, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ripstack"));
    command
        .args(args)
        .env("XDG_CONFIG_HOME", &config.0)
        .env_remove("DATABASE_URL");
    for key in ["RIPSTACK_URL", "RIPSTACK_TOKEN", "RIPSTACK_TIMEOUT"] {
        command.env_remove(key);
    }
    command.envs(env.iter().copied());
    command.output().await.unwrap()
}

/// A temporary XDG_CONFIG_HOME, removed when dropped.
struct ConfigDir(std::path::PathBuf);

impl ConfigDir {
    fn new() -> Self {
        let name = format!("ripstack-test-{}", ripstack::tokens::generate());
        Self(std::env::temp_dir().join(name))
    }

    /// Writes `ripstack/env` with the given permissions.
    fn write(&self, contents: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        let dir = self.0.join("ripstack");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("env");
        std::fs::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for ConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stdout_json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error}: stdout {:?}, stderr {:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

async fn recording_ipstack(h: &Harness) -> Arc<Mutex<Vec<String>>> {
    let requested = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder(Arc::clone(&requested)))
        .mount(&h.upstream)
        .await;
    requested
}

#[sqlx::test]
async fn lookup_prints_the_answer(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    recording_ipstack(&h).await;
    let url = serve(&h).await;

    let args = [
        "lookup",
        "1.1.1.1",
        "--fields",
        "country_code,ip",
        "--show-cache",
    ];
    let output = ripstack(&url, &h.token, &args).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout_json(&output),
        json!({ "ip": "1.1.1.1", "country_code": "US" })
    );
    assert!(stderr(&output).contains("cache: MISS"));

    let output = ripstack(&url, &h.token, &args).await;
    assert!(stderr(&output).contains("cache: HIT"));

    // Pretty by default, one line with --compact.
    assert!(String::from_utf8_lossy(&output.stdout).lines().count() > 1);
    let output = ripstack(
        &url,
        &h.token,
        &["lookup", "1.1.1.1", "--fields", "ip", "--compact"],
    )
    .await;
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "{\"ip\":\"1.1.1.1\"}\n"
    );
}

#[sqlx::test]
async fn lookup_splits_long_lists_into_bulk_requests(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    let requested = recording_ipstack(&h).await;
    let url = serve(&h).await;

    // 60 IPs, more than the 50 a bulk request allows, given as arguments and with commas.
    let ips: Vec<String> = (1..=60).map(|i| format!("1.1.1.{i}")).collect();
    let mut args = vec!["lookup", "--fields", "ip"];
    let joined = ips[..10].join(",");
    args.push(&joined);
    args.extend(ips[10..].iter().map(String::as_str));

    let output = ripstack(&url, &h.token, &args).await;
    assert!(output.status.success(), "{}", stderr(&output));
    let expected: Vec<Value> = ips.iter().map(|ip| json!({ "ip": ip })).collect();
    assert_eq!(stdout_json(&output), Value::Array(expected));
    assert_eq!(requested.lock().unwrap().len(), 60);
}

#[sqlx::test]
async fn check_looks_up_the_requester(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    recording_ipstack(&h).await;
    let url = serve(&h).await;

    let output = ripstack(&url, &h.token, &["check", "--fields", "ip"]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    // The test app sees every request as coming from 10.1.2.3, a private
    // address: answered locally.
    assert_eq!(stdout_json(&output), json!({ "ip": "10.1.2.3" }));
}

#[sqlx::test]
async fn reports_errors_with_a_failure_status(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    let url = serve(&h).await;

    let output = ripstack(&url, "rps_wrong", &["lookup", "1.1.1.1"]).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains("401 Unauthorized: invalid_access_key"),
        "{}",
        stderr(&output)
    );

    let output = ripstack("http://127.0.0.1:9", &h.token, &["lookup", "1.1.1.1"]).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("could not reach ripstack"),
        "{}",
        stderr(&output)
    );

    // Invalid IPs are refused before any request.
    let output = ripstack(&url, &h.token, &["lookup", "not-an-ip"]).await;
    assert_eq!(output.status.code(), Some(2));
}

#[sqlx::test]
async fn reads_the_settings_file(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    recording_ipstack(&h).await;
    let url = serve(&h).await;

    let config = ConfigDir::new();
    config.write(
        &format!(
            "# ripstack\nRIPSTACK_URL={url}\nexport RIPSTACK_TOKEN=\"{}\"\nRIPSTACK_TIMEOUT=10s\n",
            h.token
        ),
        0o600,
    );
    let output = run(&config, &[], &["lookup", "1.1.1.1", "--fields", "ip"]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout_json(&output), json!({ "ip": "1.1.1.1" }));
    assert!(!stderr(&output).contains("warning"), "{}", stderr(&output));
}

#[sqlx::test]
async fn flags_and_environment_override_the_settings_file(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    recording_ipstack(&h).await;
    let url = serve(&h).await;

    let config = ConfigDir::new();
    config.write(
        "RIPSTACK_URL=http://127.0.0.1:9\nRIPSTACK_TOKEN=rps_wrong\nRIPSTACK_TIMEOUT=not-a-duration\n",
        0o600,
    );
    let output = run(
        &config,
        &[
            ("RIPSTACK_TOKEN", h.token.as_str()),
            ("RIPSTACK_TIMEOUT", "10s"),
        ],
        &["check", "--url", &url, "--fields", "ip"],
    )
    .await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout_json(&output), json!({ "ip": "10.1.2.3" }));

    // Without the override, the file's invalid timeout is reported with its origin.
    let output = run(
        &config,
        &[("RIPSTACK_TOKEN", h.token.as_str())],
        &["check", "--url", &url],
    )
    .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("RIPSTACK_TIMEOUT in"),
        "{}",
        stderr(&output)
    );
}

#[sqlx::test]
async fn warns_when_others_can_read_the_token(pool: PgPool) {
    let h = harness(pool, Duration::from_secs(3600), true).await;
    recording_ipstack(&h).await;
    let url = serve(&h).await;

    let config = ConfigDir::new();
    config.write(
        &format!("RIPSTACK_URL={url}\nRIPSTACK_TOKEN={}\n", h.token),
        0o644,
    );
    let output = run(&config, &[], &["lookup", "1.1.1.1"]).await;
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("chmod 600"), "{}", stderr(&output));
}

#[tokio::test]
async fn explains_where_to_put_a_missing_token() {
    let config = ConfigDir::new();
    let output = run(&config, &[], &["lookup", "1.1.1.1"]).await;
    assert_eq!(output.status.code(), Some(1));
    let expected = format!(
        "add RIPSTACK_TOKEN=… to {}",
        config.0.join("ripstack/env").display()
    );
    assert!(stderr(&output).contains(&expected), "{}", stderr(&output));
}
