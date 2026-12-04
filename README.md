# ripstack

A caching, drop-in replacement for the [ipstack](https://ipstack.com) API.

> [!NOTE]
> This project was created with [Claude](https://www.anthropic.com/claude).

Internal services call ripstack exactly as they would call `api.ipstack.com`. ripstack answers from its PostgreSQL cache when it can and only spends an ipstack credit when it must.

## Usage

Point clients at ripstack instead of `https://api.ipstack.com` and give them a ripstack token (see [Tokens](#tokens)) instead of the ipstack access key:

```sh
curl "http://ripstack:8080/134.201.250.155?access_key=rps_…"
curl "http://ripstack:8080/134.201.250.155,2001:db8::1?access_key=rps_…&fields=country_code,location.capital"
curl -H "Authorization: Bearer rps_…" "http://ripstack:8080/check"
```

| Endpoint | Description |
| --- | --- |
| `GET /{ip}` | Standard lookup, returns one object. |
| `GET /{ip},{ip},…` | Bulk lookup (up to 50 IPs), returns an array in request order. |
| `GET /check` | Looks up the requester's IP (see `TRUSTED_PROXIES`). |
| `GET /healthz` | Returns `200` when the database is reachable. |

Supported query parameters: `access_key`, `fields` (including `main` and dotted paths such as `location.capital`), `hostname`, `security`, `language` and `callback` (JSONP). The token may also be sent as `Authorization: Bearer <token>`.

Each successful response carries an `X-Ripstack-Cache` header: `HIT` (everything came from the cache), `MISS` (ipstack was called), `STALE` (ipstack failed and expired entries were served) or `LOCAL` (every IP was private or reserved, see below).

### Differences from ipstack

- `output=xml` is not supported and returns a `function_access_restricted` error.
- `/check` resolves the requester's IP itself, because ipstack would only see ripstack's IP.
- Errors use ipstack's envelope (`{"success": false, "error": {"code", "type", "info"}}`) with the HTTP statuses of ipstack's OpenAPI definition (`401` for token errors, `404` for unknown routes…). Invalid input gets a `400` (`invalid_ip_address`, `too_many_ips`, `invalid_language`, `invalid_callback`).
- ipstack errors are relayed as they are, with a `502` status when ipstack answered `200`. When ipstack rejects ripstack's own access key, clients get `upstream_misconfigured` instead, so they don't think their token is wrong.

### Command-line client

The `ripstack` binary is also a client for a ripstack server, handy for looking up IPs from a terminal or a script. It prints the JSON answer on stdout (pipe it to `jq`), errors on stderr with a non-zero exit status, and sends the token in the `Authorization` header rather than the URL.

```sh
export RIPSTACK_URL=http://ripstack:8080 RIPSTACK_TOKEN=rps_…
ripstack lookup 134.201.250.155
ripstack lookup 1.1.1.1 8.8.8.8,2001:db8::1 --fields country_code,city
ripstack lookup $(cat ips.txt) --compact      # more than 50 IPs are split into several bulk requests
ripstack check --security --show-cache        # this machine's IP; "cache: HIT|MISS|STALE" on stderr
```

Options: `--fields`, `--hostname`, `--security`, `--language`, `--compact`, `--show-cache`, `--timeout` (`RIPSTACK_TIMEOUT`, `30s` by default). The client commands need no database.

Instead of exporting variables, you can keep the settings in `$XDG_CONFIG_HOME/ripstack/env` (`~/.config/ripstack/env` by default), in `.env` format. Flags and environment variables take precedence over it, and only `RIPSTACK_URL`, `RIPSTACK_TOKEN` and `RIPSTACK_TIMEOUT` are read from it. The client warns when other users can read a file holding a token.

```sh
mkdir -p ~/.config/ripstack
install -m 600 /dev/stdin ~/.config/ripstack/env <<'EOF'
RIPSTACK_URL=http://ripstack:8080
RIPSTACK_TOKEN=rps_…
EOF
```

## How caching works

- There is one cache entry per IP and language. ripstack always fetches the full object from ipstack and applies `fields` itself, so every `fields` variant shares one credit.
- An entry fetched with `hostname=1` or `security=1` also answers requests without them (the extra modules are removed from the response). When an entry is refreshed, it keeps the modules it already had.
- Entries are used for `CACHE_TTL` (30 days by default). After that, the next request refetches the entry.
- If ipstack fails (unreachable, quota reached, 5xx…) and `SERVE_STALE_ON_ERROR` is on, expired entries are served rather than failing.
- `time_zone.current_time`, `gmt_offset`, `code` and `is_daylight_saving` are recomputed from `time_zone.id` at serve time, so cached answers show the current time.
- Bulk requests only send the IPs that missed the cache to ipstack. If the ipstack plan has no bulk endpoint (`batch_not_supported_on_plan`), ripstack looks them up one by one instead, `IPSTACK_CONCURRENCY` at a time, and tries bulk again an hour later, in case the plan changed. A refused bulk request costs no credit. When some of those lookups fail, the answers that did arrive are cached all the same.
- Private and reserved addresses (`10/8`, `127/8`, `192.168/16`, carrier-grade NAT, link-local, documentation, multicast, IPv6 unique local and link-local…, see [`src/reserved.rs`](src/reserved.rs)) never reach ipstack or the cache: ipstack cannot locate them, so asking would only spend a credit and tell a third party about the internal network. They are answered locally, the way ipstack answers them (`ip` and `type` set, everything else `null`, latitude and longitude `0.0`). Addresses that embed a public IPv4 address (NAT64 `64:ff9b::/96`, 6to4, Teredo) go to ipstack as usual.
- Concurrent requests for the same uncached IP make a single ipstack call: the first one fetches it while the others wait for its answer. This holds within one ripstack process; with several replicas, each may still fetch the same IP once.

## Configuration

Settings come from environment variables (or the matching `--flags`, see `ripstack serve --help`). Durations are written like `10s`, `1h30m`, `30d` or `2 weeks` (days are 24 hours).

| Variable | Default | Description |
| --- | --- | --- |
| `DATABASE_URL` | (required) | PostgreSQL connection URL. |
| `IPSTACK_ACCESS_KEY` | (required for `serve`) | Access key for the real ipstack API. |
| `IPSTACK_BASE_URL` | `https://api.ipstack.com` | ipstack base URL (use `http://` on plans without HTTPS). |
| `IPSTACK_TIMEOUT` | `10s` | Timeout for ipstack requests. |
| `IPSTACK_BULK` | `auto` | `auto`: use ipstack's bulk endpoint until the plan refuses it; `never`: always look up IPs one by one. |
| `IPSTACK_CONCURRENCY` | `4` | How many IPs are looked up at the same time when not in bulk. |
| `CACHE_TTL` | `30d` | How long a cached answer is used before ipstack is called again. |
| `SERVE_STALE_ON_ERROR` | `true` | Serve expired entries when ipstack fails. |
| `TRUSTED_PROXIES` | (none) | Comma-separated CIDRs of reverse proxies whose `X-Forwarded-For` is trusted for `/check`. |
| `LISTEN_ADDR` | `[::]:8080` | Address to listen on. |
| `DATABASE_MAX_CONNECTIONS` | `10` | Size of the database connection pool. |
| `MIGRATE_ON_START` | `true` | Apply pending migrations when `serve` starts. |
| `LOG_FORMAT` | `text` | `text` or `json`. |
| `RUST_LOG` | `info,sqlx=warn` | Log filter. |

Access keys are never logged: request logs only contain the path.

## Tokens

```sh
ripstack token create billing-service   # prints the token once; only its SHA-256 hash is stored
ripstack token list                     # name, prefix, creation, last use, revocation
ripstack token revoke billing-service   # rejected from now on, kept for the record
ripstack token delete billing-service
```

The `token` and `cache` commands apply pending migrations first, so they work on a new database before the server has ever started.

## Cache maintenance

```sh
ripstack cache stats
ripstack cache purge --older-than 90d
ripstack cache purge --ip 1.2.3.4
ripstack cache purge --all
```

Expired entries are kept on purpose: they are the fallback when ipstack fails. Purge old ones from time to time if the table grows too much.

## Installing the binary

Each release has static binaries for `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin` and `x86_64-apple-darwin`, handy for the [command-line client](#command-line-client):

```sh
target=x86_64-unknown-linux-musl
curl -fsSLO "https://github.com/Fjordmail/ripstack/releases/latest/download/ripstack-$target.tar.gz"
gh attestation verify "ripstack-$target.tar.gz" --repo Fjordmail/ripstack   # built by this repository's workflow
tar -xzf "ripstack-$target.tar.gz"
install -m 755 "ripstack-$target/ripstack" ~/.local/bin/
```

Each release also has `SHA256SUMS` and `ripstack.sigstore.json`, the signed build provenance of every archive as a Sigstore bundle. It lets you check an archive without GitHub's API: `gh attestation verify "ripstack-$target.tar.gz" --repo Fjordmail/ripstack --bundle ripstack.sigstore.json` (or `cosign verify-blob-attestation`).

Release candidates are on the [releases page](https://github.com/Fjordmail/ripstack/releases) too, marked as pre-releases. The macOS binaries are not notarized: Gatekeeper may block one downloaded with a browser, but not with `curl`.

## Running

The container image runs `ripstack serve` by default; other commands work the same way (`docker run … ripstack token create billing-service`).

```sh
docker build -t ripstack .
docker run --rm -p 8080:8080 -e DATABASE_URL=… -e IPSTACK_ACCESS_KEY=… ripstack
```

## Development

With Nix and direnv, `direnv allow` loads the dev shell from `flake.nix` and the variables from `.env` (copy `.env.example`). Without direnv, use `nix develop`.

```sh
docker compose up -d --wait   # local PostgreSQL on 127.0.0.1:5432
cargo run -- serve
cargo clippy --all-targets -- -D warnings
cargo test                    # end-to-end tests need DATABASE_URL; each test gets its own database
yamllint --strict .
cargo deny check              # advisories, licenses, bans (deny.toml)
```

Outgoing TLS (ipstack, and PostgreSQL when it uses TLS) goes through rustls with aws-lc-rs as the only crypto provider, which prefers post-quantum key exchange (X25519MLKEM768). `deny.toml` bans ring and OpenSSL.

### CI and releases

- **CI** (`.github/workflows/ci.yaml`) runs on pull requests, the merge queue and `master`: `fmt`, `clippy`, `test` (with PostgreSQL), `yamllint`, `deny` and, for pull requests, `docker`, which builds the image and runs `.github/smoke-test.sh` against it.
- **Release** (`.github/workflows/release.yaml`) publishes a release candidate for every push to `master`: `v<version>-rc.<n>`, where the version comes from `Cargo.toml`. A candidate is a GitHub pre-release with static binaries for Linux (x86-64 and arm64, musl) and macOS (Apple silicon and Intel), their `SHA256SUMS` and build provenance attestations (also published as `ripstack.sigstore.json`), plus the image `ghcr.io/fjordmail/ripstack:<version>-rc.<n>` (also tagged `edge` and `sha-…`), smoke tested before it is pushed. Pushes that arrive while a release is running may be folded into the next candidate.
- **Promote** (`.github/workflows/promote.yaml`, run by hand from the Actions tab, or `gh workflow run promote.yaml -f candidate=v0.1.0-rc.3`; the latest candidate by default) turns a candidate into the release `v<version>` without rebuilding: it checks the candidate's checksums and attestations, tags its image `<version>`, `<major>.<minor>` and `latest`, and publishes the same binaries on the same commit. `ripstack --version` shows the version and commit, never the `-rc` suffix, so the bits are the same before and after. Then bump the version in `Cargo.toml`: until then, pushes to `master` publish no new candidates.
- **Renovate** (`renovate.json5`) keeps crates, images, actions and `flake.lock` up to date, and merges everything but majors once the checks pass.

### Repository settings

The rulesets in `.github/rulesets/` protect the repository. On `master`: signed, linear history, pull requests with resolved conversations, and the six CI checks; repository admins may bypass it through pull requests only. `v*` tags cannot be moved or deleted.

## License

[MIT](LICENSE)
