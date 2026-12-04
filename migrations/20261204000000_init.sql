-- API tokens used by internal services to call ripstack.
-- Only the SHA-256 hash of each token is stored.
CREATE TABLE api_tokens (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    token_hash BYTEA NOT NULL UNIQUE,
    token_prefix TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ
);

-- Cached ipstack answers, one row per IP address and language.
-- `response` is the full upstream object; `fields` filtering happens at serve time.
-- It is stored as JSON (not JSONB) to keep ipstack's key order.
CREATE TABLE ip_cache (
    ip TEXT NOT NULL,
    language TEXT NOT NULL,
    has_hostname BOOLEAN NOT NULL,
    has_security BOOLEAN NOT NULL,
    response JSON NOT NULL,
    fetched_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (ip, language)
);

CREATE INDEX ip_cache_fetched_at_idx ON ip_cache (fetched_at);
