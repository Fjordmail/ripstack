//! The lookup cache, stored in PostgreSQL.

use std::collections::HashMap;
use std::net::IpAddr;

use serde_json::Value;
use sqlx::PgPool;
use time::OffsetDateTime;

#[derive(Debug, Clone)]
pub struct Entry {
    pub response: Value,
    pub has_hostname: bool,
    pub has_security: bool,
    pub fetched_at: OffsetDateTime,
}

pub async fn get_many(
    pool: &PgPool,
    ips: &[IpAddr],
    language: &str,
) -> sqlx::Result<HashMap<IpAddr, Entry>> {
    let keys: Vec<String> = ips.iter().map(ToString::to_string).collect();
    let rows: Vec<(String, bool, bool, String, OffsetDateTime)> = sqlx::query_as(
        "SELECT ip, has_hostname, has_security, response::text, fetched_at
         FROM ip_cache WHERE language = $1 AND ip = ANY($2)",
    )
    .bind(language)
    .bind(&keys)
    .fetch_all(pool)
    .await?;

    let mut entries = HashMap::with_capacity(rows.len());
    for (ip, has_hostname, has_security, response, fetched_at) in rows {
        let (Ok(ip), Ok(response)) = (ip.parse(), serde_json::from_str(&response)) else {
            tracing::warn!(ip, language, "ignoring unreadable cache entry");
            continue;
        };
        entries.insert(
            ip,
            Entry {
                response,
                has_hostname,
                has_security,
                fetched_at,
            },
        );
    }
    Ok(entries)
}

pub async fn put(
    pool: &PgPool,
    ip: IpAddr,
    language: &str,
    has_hostname: bool,
    has_security: bool,
    response: &Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO ip_cache (ip, language, has_hostname, has_security, response, fetched_at)
         VALUES ($1, $2, $3, $4, $5::json, now())
         ON CONFLICT (ip, language) DO UPDATE SET
            has_hostname = excluded.has_hostname,
            has_security = excluded.has_security,
            response = excluded.response,
            fetched_at = excluded.fetched_at",
    )
    .bind(ip.to_string())
    .bind(language)
    .bind(has_hostname)
    .bind(has_security)
    .bind(response.to_string())
    .execute(pool)
    .await?;
    Ok(())
}

/// Deletes entries fetched before `before` (all entries when `None`),
/// optionally only for one IP. Returns the number of deleted entries.
pub async fn purge(
    pool: &PgPool,
    before: Option<OffsetDateTime>,
    ip: Option<IpAddr>,
) -> sqlx::Result<u64> {
    let result = sqlx::query(
        "DELETE FROM ip_cache
         WHERE ($1::timestamptz IS NULL OR fetched_at < $1)
           AND ($2::text IS NULL OR ip = $2)",
    )
    .bind(before)
    .bind(ip.map(|ip| ip.to_string()))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

#[derive(Debug, sqlx::FromRow)]
pub struct Stats {
    pub entries: i64,
    pub fresh: i64,
    pub oldest: Option<OffsetDateTime>,
    pub newest: Option<OffsetDateTime>,
}

pub async fn stats(pool: &PgPool, fresh_after: OffsetDateTime) -> sqlx::Result<Stats> {
    sqlx::query_as(
        "SELECT count(*) AS entries,
                count(*) FILTER (WHERE fetched_at >= $1) AS fresh,
                min(fetched_at) AS oldest,
                max(fetched_at) AS newest
         FROM ip_cache",
    )
    .bind(fresh_after)
    .fetch_one(pool)
    .await
}
