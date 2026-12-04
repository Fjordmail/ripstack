//! API tokens for internal clients.
//!
//! Tokens are 256-bit random values, so a fast SHA-256 hash is enough to
//! protect them at rest (no need for a password hash like bcrypt).

use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;

const PREFIX: &str = "rps_";
/// Characters of the token kept in clear, to tell tokens apart in listings.
const DISPLAY_PREFIX_LEN: usize = PREFIX.len() + 8;

pub fn generate() -> String {
    let bytes: [u8; 32] = rand::random();
    format!("{PREFIX}{}", hex::encode(bytes))
}

pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[derive(Debug, sqlx::FromRow)]
pub struct Token {
    pub id: i64,
    pub name: String,
    pub token_prefix: String,
    pub created_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
    pub revoked_at: Option<OffsetDateTime>,
}

/// Creates a token and returns its plaintext, which is never stored.
pub async fn create(pool: &PgPool, name: &str) -> sqlx::Result<String> {
    let token = generate();
    sqlx::query("INSERT INTO api_tokens (name, token_hash, token_prefix) VALUES ($1, $2, $3)")
        .bind(name)
        .bind(hash(&token))
        .bind(&token[..DISPLAY_PREFIX_LEN])
        .execute(pool)
        .await?;
    Ok(token)
}

pub async fn list(pool: &PgPool) -> sqlx::Result<Vec<Token>> {
    sqlx::query_as(
        "SELECT id, name, token_prefix, created_at, last_used_at, revoked_at
         FROM api_tokens ORDER BY name",
    )
    .fetch_all(pool)
    .await
}

/// Revokes a token by name. Returns whether an active token was revoked.
pub async fn revoke(pool: &PgPool, name: &str) -> sqlx::Result<bool> {
    let result = sqlx::query(
        "UPDATE api_tokens SET revoked_at = now() WHERE name = $1 AND revoked_at IS NULL",
    )
    .bind(name)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Deletes a token by name, revoked or not. Returns whether one existed.
pub async fn delete(pool: &PgPool, name: &str) -> sqlx::Result<bool> {
    let result = sqlx::query("DELETE FROM api_tokens WHERE name = $1")
        .bind(name)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Returns the name of the active token matching `token`, if any.
pub async fn authenticate(pool: &PgPool, token: &str) -> sqlx::Result<Option<String>> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, name FROM api_tokens WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(hash(token))
    .fetch_optional(pool)
    .await?;

    let Some((id, name)) = row else {
        return Ok(None);
    };

    // Record usage at most once a minute per token, off the request path.
    let pool = pool.clone();
    tokio::spawn(async move {
        let result = sqlx::query(
            "UPDATE api_tokens SET last_used_at = now()
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
        )
        .bind(id)
        .execute(&pool)
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "could not record token usage");
        }
    });

    Ok(Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_unique_and_prefixed() {
        let a = generate();
        let b = generate();
        assert_ne!(a, b);
        assert!(a.starts_with(PREFIX));
        assert_eq!(a.len(), PREFIX.len() + 64);
    }

    #[test]
    fn hash_is_sha256() {
        assert_eq!(
            hex::encode(hash("abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
