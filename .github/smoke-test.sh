#!/usr/bin/env bash
# Smoke test of a built image, against the PostgreSQL service of the CI job
# (127.0.0.1:5432, user and password `postgres`).
#
#   .github/smoke-test.sh <image> <revision>
set -euo pipefail

image=$1
revision=$2
database_url=postgres://postgres:postgres@127.0.0.1:5432/postgres
container=ripstack-smoke

cleanup() {
  status=$?
  if [ "$status" -ne 0 ]; then
    docker logs "$container" 2>&1 || true
  fi
  docker rm -f "$container" >/dev/null 2>&1 || true
  exit "$status"
}
trap cleanup EXIT

run() {
  docker run --rm --network host -e DATABASE_URL="$database_url" "$image" "$@"
}

echo "The binary reports the commit it was built from"
docker run --rm "$image" --version | tee /dev/stderr | grep -qF "(${revision:0:12})"

echo "Admin commands work on a new database (they apply the migrations)"
token=$(run token create smoke-test)

echo "The server answers"
# An unroutable ipstack: the test needs no credits, only ripstack's own answers.
docker run -d --name "$container" --network host \
  -e DATABASE_URL="$database_url" \
  -e IPSTACK_ACCESS_KEY=unused \
  -e IPSTACK_BASE_URL=http://127.0.0.1:9 \
  -e LISTEN_ADDR=127.0.0.1:8080 \
  "$image" >/dev/null
for _ in $(seq 30); do
  curl -fsS http://127.0.0.1:8080/healthz >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS http://127.0.0.1:8080/healthz

status() {
  curl -s -o /dev/null -w '%{http_code}' "$1"
}
test "$(status "http://127.0.0.1:8080/1.1.1.1")" = 401
test "$(status "http://127.0.0.1:8080/1.1.1.1?access_key=rps_wrong")" = 401
# A valid token gets through to (the unreachable) ipstack.
test "$(status "http://127.0.0.1:8080/1.1.1.1?access_key=$token")" = 502

echo "The client command reaches the server and reports its error"
if output=$(docker run --rm --network host \
  -e RIPSTACK_URL=http://127.0.0.1:8080 -e RIPSTACK_TOKEN="$token" \
  "$image" lookup 1.1.1.1 2>&1); then
  echo "lookup should have failed: $output" >&2
  exit 1
fi
echo "$output" | tee /dev/stderr | grep -qF "502 Bad Gateway: upstream_unavailable"

echo
echo "Smoke test passed"
