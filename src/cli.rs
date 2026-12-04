//! Command-line interface: the server, its admin commands and a client share one binary.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Args, Parser, Subcommand, ValueEnum};
use ipnet::IpNet;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::client::{self, Client};
use crate::client_config;
use crate::server::{self, AppState};
use crate::{MIGRATOR, cache, lookup, tokens, upstream};

#[derive(Debug, Parser)]
#[command(version = env!("RIPSTACK_VERSION"), about = "A caching, drop-in replacement for the ipstack API")]
pub struct Cli {
    /// Log output format.
    #[arg(long, env = "LOG_FORMAT", value_enum, default_value_t = LogFormat::Text, global = true)]
    log_format: LogFormat,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server.
    Serve(ServeArgs),
    /// Apply pending database migrations.
    Migrate(Database),
    /// Manage API tokens.
    #[command(subcommand)]
    Token(TokenCommand),
    /// Manage the lookup cache.
    #[command(subcommand)]
    Cache(CacheCommand),
    /// Look up IP addresses through a ripstack server, and print the JSON answer.
    Lookup(LookupArgs),
    /// Look up the IP address this machine reaches a ripstack server from.
    Check(ClientArgs),
}

/// The database, for the server and its admin commands.
#[derive(Debug, Args)]
struct Database {
    /// PostgreSQL connection URL.
    #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
    database_url: String,
}

#[derive(Debug, Args)]
struct ServeArgs {
    #[command(flatten)]
    database: Database,

    /// Address to listen on.
    #[arg(long, env = "LISTEN_ADDR", default_value = "[::]:8080")]
    listen: SocketAddr,

    /// Access key for the real ipstack API.
    #[arg(long, env = "IPSTACK_ACCESS_KEY", hide_env_values = true)]
    ipstack_access_key: String,

    /// Base URL of the real ipstack API.
    #[arg(
        long,
        env = "IPSTACK_BASE_URL",
        default_value = "https://api.ipstack.com"
    )]
    ipstack_base_url: String,

    /// Timeout for requests to ipstack.
    #[arg(long, env = "IPSTACK_TIMEOUT", default_value = "10s", value_parser = crate::duration::parse)]
    ipstack_timeout: Duration,

    /// Use ipstack's bulk endpoint for several IPs: `auto` until the plan refuses it
    /// (then one by one, trying bulk again an hour later), or `never`.
    #[arg(long, env = "IPSTACK_BULK", value_enum, default_value_t = upstream::BulkMode::Auto)]
    ipstack_bulk: upstream::BulkMode,

    /// How many IPs are looked up at the same time when not in bulk.
    #[arg(long, env = "IPSTACK_CONCURRENCY", default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..))]
    ipstack_concurrency: u16,

    /// How long a cached answer is used before ipstack is asked again.
    #[arg(long, env = "CACHE_TTL", default_value = "30d", value_parser = crate::duration::parse)]
    cache_ttl: Duration,

    /// Answer from expired cache entries when ipstack fails.
    #[arg(long, env = "SERVE_STALE_ON_ERROR", default_value_t = true, action = clap::ArgAction::Set)]
    serve_stale_on_error: bool,

    /// Comma-separated CIDRs of reverse proxies whose X-Forwarded-For is trusted (for /check).
    #[arg(long, env = "TRUSTED_PROXIES", value_delimiter = ',')]
    trusted_proxies: Vec<IpNet>,

    /// Maximum number of database connections.
    #[arg(long, env = "DATABASE_MAX_CONNECTIONS", default_value_t = 10)]
    database_max_connections: u32,

    /// Apply pending migrations at startup.
    #[arg(long, env = "MIGRATE_ON_START", default_value_t = true, action = clap::ArgAction::Set)]
    migrate_on_start: bool,
}

#[derive(Debug, Subcommand)]
enum TokenCommand {
    /// Create a token and print it. It cannot be shown again.
    Create {
        /// A unique name for the client using the token, e.g. `billing-service`.
        name: String,
        #[command(flatten)]
        database: Database,
    },
    /// List tokens.
    List(Database),
    /// Revoke a token: requests using it are rejected from now on.
    Revoke {
        name: String,
        #[command(flatten)]
        database: Database,
    },
    /// Delete a token, revoked or not.
    Delete {
        name: String,
        #[command(flatten)]
        database: Database,
    },
}

impl TokenCommand {
    fn database(&self) -> &Database {
        match self {
            Self::Create { database, .. }
            | Self::Revoke { database, .. }
            | Self::Delete { database, .. }
            | Self::List(database) => database,
        }
    }
}

#[derive(Debug, Subcommand)]
enum CacheCommand {
    /// Show cache statistics.
    Stats {
        /// TTL used to count fresh entries.
        #[arg(long, env = "CACHE_TTL", default_value = "30d", value_parser = crate::duration::parse)]
        cache_ttl: Duration,
        #[command(flatten)]
        database: Database,
    },
    /// Delete cache entries.
    Purge {
        /// Only delete entries older than this, e.g. `90d`.
        #[arg(long, value_parser = crate::duration::parse, required_unless_present_any = ["ip", "all"])]
        older_than: Option<Duration>,
        /// Only delete entries for this IP.
        #[arg(long)]
        ip: Option<IpAddr>,
        /// Delete every entry.
        #[arg(long, conflicts_with_all = ["older_than", "ip"])]
        all: bool,
        #[command(flatten)]
        database: Database,
    },
}

impl CacheCommand {
    fn database(&self) -> &Database {
        match self {
            Self::Stats { database, .. } | Self::Purge { database, .. } => database,
        }
    }
}

#[derive(Debug, Args)]
struct LookupArgs {
    /// IP addresses to look up (IPv4 or IPv6), separated by spaces or commas.
    #[arg(required = true, value_delimiter = ',')]
    ips: Vec<IpAddr>,
    #[command(flatten)]
    client: ClientArgs,
}

#[derive(Debug, Args)]
struct ClientArgs {
    /// URL of the ripstack server [default: http://localhost:8080].
    ///
    /// Flags and environment variables override `$XDG_CONFIG_HOME/ripstack/env`
    /// (`~/.config/ripstack/env`), which may set RIPSTACK_URL, RIPSTACK_TOKEN
    /// and RIPSTACK_TIMEOUT.
    #[arg(long, env = "RIPSTACK_URL")]
    url: Option<String>,
    /// API token (see `ripstack token create`).
    #[arg(long, env = "RIPSTACK_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Only return these fields, e.g. `main` or `country_code,location.capital`.
    #[arg(long)]
    fields: Option<String>,
    /// Include the hostname.
    #[arg(long)]
    hostname: bool,
    /// Include the security module (proxy, Tor, threat level…).
    #[arg(long)]
    security: bool,
    /// Language of the names, e.g. `de` or `pt-br`.
    #[arg(long)]
    language: Option<String>,
    /// Print the JSON on one line.
    #[arg(long)]
    compact: bool,
    /// Print where the answer came from (HIT, MISS or STALE) on stderr.
    #[arg(long)]
    show_cache: bool,
    /// Timeout for each request [default: 30s].
    #[arg(long, env = "RIPSTACK_TIMEOUT", value_parser = crate::duration::parse)]
    timeout: Option<Duration>,
}

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    init_tracing(cli.log_format);

    match cli.command {
        Command::Serve(args) => serve(args).await,
        Command::Migrate(database) => {
            let pool = connect(&database.database_url, 1).await?;
            MIGRATOR.run(&pool).await?;
            eprintln!("Migrations applied.");
            Ok(())
        }
        // Admin commands may run before the server ever started on a new database.
        Command::Token(command) => {
            let pool = connect(&command.database().database_url, 1).await?;
            MIGRATOR.run(&pool).await?;
            token(&pool, command).await
        }
        Command::Cache(command) => {
            let pool = connect(&command.database().database_url, 1).await?;
            MIGRATOR.run(&pool).await?;
            cache_command(&pool, command).await
        }
        Command::Lookup(args) => {
            let (client, query) = args.client.connect()?;
            let answer = client.lookup(&args.ips, &query).await?;
            args.client.print(&answer)
        }
        Command::Check(args) => {
            let (client, query) = args.connect()?;
            let answer = client.check(&query).await?;
            args.print(&answer)
        }
    }
}

impl ClientArgs {
    /// Flags and environment variables first, then the settings file, then defaults.
    fn connect(&self) -> anyhow::Result<(Client, client::Query)> {
        let path = client_config::path();
        let file = client_config::load(path.as_deref())?;
        let shown = path.as_ref().map_or_else(
            || "~/.config/ripstack/env".to_owned(),
            |path| path.display().to_string(),
        );

        let url = self
            .url
            .clone()
            .or(file.url)
            .unwrap_or_else(|| "http://localhost:8080".to_owned());
        let token = self.token.clone().or(file.token).with_context(|| {
            format!(
                "no API token: pass --token, set {}, or add {}=… to {shown}",
                client_config::TOKEN,
                client_config::TOKEN
            )
        })?;
        let timeout = match (self.timeout, file.timeout) {
            (Some(timeout), _) => timeout,
            (None, Some(timeout)) => crate::duration::parse(&timeout).map_err(|error| {
                anyhow::anyhow!("{error} ({} in {shown})", client_config::TIMEOUT)
            })?,
            (None, None) => Duration::from_secs(30),
        };

        let client = Client::new(&url, token, timeout)?;
        let query = client::Query {
            fields: self.fields.clone(),
            hostname: self.hostname,
            security: self.security,
            language: self.language.clone(),
        };
        Ok((client, query))
    }

    fn print(&self, answer: &client::Answer) -> anyhow::Result<()> {
        if self.show_cache {
            let cache = answer.cache.map_or("unknown", |source| source.as_str());
            eprintln!("cache: {cache}");
        }
        let json = if self.compact {
            serde_json::to_string(&answer.body)?
        } else {
            serde_json::to_string_pretty(&answer.body)?
        };
        println!("{json}");
        Ok(())
    }
}

async fn connect(url: &str, max_connections: u32) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect(url)
        .await
        .context("could not connect to the database")
}

async fn serve(args: ServeArgs) -> anyhow::Result<()> {
    let pool = connect(&args.database.database_url, args.database_max_connections).await?;
    if args.migrate_on_start {
        MIGRATOR.run(&pool).await?;
    }

    let upstream = upstream::Client::new(
        &args.ipstack_base_url,
        args.ipstack_access_key,
        args.ipstack_timeout,
    )?
    .with_bulk(args.ipstack_bulk)
    .with_concurrency(args.ipstack_concurrency.into());
    let lookup = lookup::Service::new(
        pool.clone(),
        upstream,
        args.cache_ttl,
        args.serve_stale_on_error,
    )?;
    let state = AppState {
        pool,
        lookup: Arc::new(lookup),
        trusted_proxies: args.trusted_proxies.into(),
    };

    let listener = tokio::net::TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("could not listen on {}", args.listen))?;
    tracing::info!(address = %args.listen, "listening");

    axum::serve(
        listener,
        server::router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

async fn token(pool: &PgPool, command: TokenCommand) -> anyhow::Result<()> {
    match command {
        TokenCommand::Create { name, .. } => {
            let token = tokens::create(pool, &name).await.with_context(|| {
                format!("could not create token `{name}` (does it already exist?)")
            })?;
            eprintln!("Token `{name}` created. Store it now: it cannot be shown again.");
            println!("{token}");
        }
        TokenCommand::List(_) => {
            let short = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]");
            let format = |time: Option<OffsetDateTime>| {
                time.and_then(|t| t.format(short).ok())
                    .unwrap_or_else(|| "-".to_owned())
            };
            println!(
                "{:<30} {:<14} {:<17} {:<17} {:<17}",
                "NAME", "PREFIX", "CREATED", "LAST USED", "REVOKED"
            );
            for token in tokens::list(pool).await? {
                println!(
                    "{:<30} {:<14} {:<17} {:<17} {:<17}",
                    token.name,
                    token.token_prefix,
                    format(Some(token.created_at)),
                    format(token.last_used_at),
                    format(token.revoked_at),
                );
            }
        }
        TokenCommand::Revoke { name, .. } => {
            anyhow::ensure!(
                tokens::revoke(pool, &name).await?,
                "no active token named `{name}`"
            );
            eprintln!("Token `{name}` revoked.");
        }
        TokenCommand::Delete { name, .. } => {
            anyhow::ensure!(
                tokens::delete(pool, &name).await?,
                "no token named `{name}`"
            );
            eprintln!("Token `{name}` deleted.");
        }
    }
    Ok(())
}

async fn cache_command(pool: &PgPool, command: CacheCommand) -> anyhow::Result<()> {
    match command {
        CacheCommand::Stats { cache_ttl, .. } => {
            let fresh_after = OffsetDateTime::now_utc() - cache_ttl;
            let stats = cache::stats(pool, fresh_after).await?;
            let format = |time: Option<OffsetDateTime>| {
                time.and_then(|t| t.format(&Rfc3339).ok())
                    .unwrap_or_else(|| "-".to_owned())
            };
            println!("entries: {}", stats.entries);
            println!("fresh:   {}", stats.fresh);
            println!("expired: {}", stats.entries - stats.fresh);
            println!("oldest:  {}", format(stats.oldest));
            println!("newest:  {}", format(stats.newest));
        }
        CacheCommand::Purge {
            older_than,
            ip,
            all: _,
            database: _,
        } => {
            let before = older_than.map(|age| OffsetDateTime::now_utc() - age);
            let deleted = cache::purge(pool, before, ip).await?;
            eprintln!("Deleted {deleted} cache entries.");
        }
    }
    Ok(())
}

fn init_tracing(format: LogFormat) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,sqlx=warn".into());
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match format {
        LogFormat::Text => builder.init(),
        LogFormat::Json => builder.json().init(),
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("shutting down");
}
