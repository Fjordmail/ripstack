//! ripstack: a caching, drop-in replacement for the ipstack API.

pub mod cache;
pub mod cli;
pub mod client;
pub mod client_config;
pub mod client_ip;
pub mod duration;
pub mod error;
pub mod fields;
pub mod inflight;
pub mod lookup;
pub mod reserved;
pub mod server;
pub mod time_zone;
pub mod tokens;
pub mod upstream;

/// Database migrations, embedded in the binary.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!();

/// Makes aws-lc-rs the process-wide rustls crypto provider, which reqwest
/// uses. It is the only one compiled in (no ring), for its post-quantum key
/// exchange (X25519MLKEM768). Safe to call more than once.
pub fn install_crypto_provider() {
    // An error means a provider is already installed.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
