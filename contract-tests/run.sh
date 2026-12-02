#!/usr/bin/env bash
# Black-box contract tests for the FullRepo server.
#
#   ./run.sh                      start cli/target/release/fullrepo-server, run the suite, stop it
#   SERVER_URL=http://h:p ./run.sh   use an already running server (nothing started/reset)
#
# Extra arguments are passed to `cargo test` (e.g. ./run.sh -- --test-threads=4 v2_).
# Environment: KEEP_DB=1 skips the schema reset, KEEP_SERVER_LOG=1 keeps the temp dir.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"

PG_HOST=localhost
PG_PORT=55432
PG_USER=fullrepo_user
SERVER_BIN="$ROOT/cli/target/release/fullrepo-server"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-contract.XXXXXX")"
SERVER_PID=""
IDP_PID=""

cleanup() {
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    for _ in $(seq 1 50); do kill -0 "$SERVER_PID" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$SERVER_PID" 2>/dev/null || true
  fi
  if [[ -n "$IDP_PID" ]]; then kill "$IDP_PID" 2>/dev/null || true; fi
  if [[ -z "${KEEP_SERVER_LOG:-}" ]]; then rm -rf "$TMP"; else echo "server log kept in $TMP"; fi
}
trap cleanup EXIT

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
PY
}

reset_schema() {
  local db="$1"
  case "$db" in
    fullrepo_contract) ;;
    *) echo "refusing to touch database $db" >&2; exit 2 ;;
  esac
  ensure_pg
  docker exec fullrepo-test-pg psql -U "$PG_USER" -d "$db" -v ON_ERROR_STOP=1 -q \
    -c 'DROP SCHEMA IF EXISTS public CASCADE' -c 'CREATE SCHEMA public'
}

# PostgreSQL runs in Docker (never Homebrew binaries): start the container if it is not up.
ensure_pg() {
  if ! docker ps --format '{{.Names}}' | grep -qx fullrepo-test-pg; then
    docker rm -f fullrepo-test-pg >/dev/null 2>&1 || true
    docker run -d --name fullrepo-test-pg -p 127.0.0.1:$PG_PORT:5432 \
      -e POSTGRES_USER=$PG_USER -e POSTGRES_HOST_AUTH_METHOD=trust \
      --tmpfs /var/lib/postgresql/data postgres:17 >/dev/null
  fi
  for _ in $(seq 1 60); do
    docker exec fullrepo-test-pg pg_isready -U "$PG_USER" >/dev/null 2>&1 && break
    sleep 1
  done
  for d in fullrepo_contract; do
    docker exec fullrepo-test-pg psql -U "$PG_USER" -d postgres -Atc \
      "select 1 from pg_database where datname='$d'" | grep -q 1 \
      || docker exec fullrepo-test-pg createdb -U "$PG_USER" "$d"
  done
}

wait_for() {
  local url="$1"
  for _ in $(seq 1 240); do
    if [[ -n "$SERVER_PID" ]] && ! kill -0 "$SERVER_PID" 2>/dev/null; then
      echo "server exited early; log:" >&2; tail -50 "$TMP/server.log" >&2; exit 1
    fi
    # any HTTP answer (even 401) means the server is up
    if [[ "$(curl -s -o /dev/null -w '%{http_code}' "$url/api/auth/self" || true)" != "000" ]]; then return 0; fi
    sleep 0.5
  done
  echo "server did not become ready; log:" >&2; tail -50 "$TMP/server.log" >&2; exit 1
}

# Fake Keycloak: a static file server publishing the test JWKS at <issuer>/protocol/openid-connect/certs.
# The tests sign tokens with fixtures/test-rsa.pem. A server started elsewhere (SERVER_URL) must be
# configured with the same issuer: set FULLREPO_TEST_ISSUER and point fullrepo.auth.issuer at it.
start_idp() {
  local port
  port="$(free_port)"
  (cd "$HERE/fixtures/idp" && exec python3 -m http.server "$port" --bind 127.0.0.1 >"$TMP/idp.log" 2>&1) &
  IDP_PID=$!
  export FULLREPO_TEST_ISSUER="http://127.0.0.1:$port/realms/iso"
  for _ in $(seq 1 50); do
    [[ "$(curl -s -o /dev/null -w '%{http_code}' "$FULLREPO_TEST_ISSUER/protocol/openid-connect/certs" || true)" == 200 ]] && return 0
    sleep 0.1
  done
  echo "fake IdP did not start" >&2; exit 1
}

if [[ -n "${SERVER_URL:-}" ]]; then
  export FULLREPO_BASE_URL="$SERVER_URL"
  echo "using running server $FULLREPO_BASE_URL (FULLREPO_TEST_ISSUER=${FULLREPO_TEST_ISSUER:?set it to the issuer of that server})"
else
  start_idp
  PORT="$(free_port)"
  mkdir -p "$TMP/blobs"
  export FULLREPO_BASE_URL="http://127.0.0.1:$PORT"
  export FULLREPO_BLOB_DIR="$TMP/blobs"
  DB=fullrepo_contract
  if [[ ! -x "$SERVER_BIN" ]]; then
    echo "Server not built: $SERVER_BIN (cd cli && cargo build --release -p fullrepo-server)" >&2
    exit 1
  fi
  [[ -z "${KEEP_DB:-}" ]] && reset_schema "$DB"
  FULLREPO_DATABASE_URL="postgres://$PG_USER@$PG_HOST:$PG_PORT/$DB" \
  FULLREPO_PORT="$PORT" \
  FULLREPO_AUTH_ISSUER="$FULLREPO_TEST_ISSUER" \
  FULLREPO_PUBLIC_BASE_URL="$FULLREPO_BASE_URL" \
  FULLREPO_AUTH_COOKIE_SECURE=false \
  FULLREPO_BLOB_PATH="$TMP/blobs" \
    "$SERVER_BIN" >"$TMP/server.log" 2>&1 &
  SERVER_PID=$!
  echo "started server pid $SERVER_PID on $FULLREPO_BASE_URL (log $TMP/server.log)"
  wait_for "$FULLREPO_BASE_URL"
fi

cd "$HERE"
set +e
cargo test --no-fail-fast "$@"
STATUS=$?
set -e
exit $STATUS
