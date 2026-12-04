#!/usr/bin/env bash
# End-to-end tests: real FullRepo server + real PostgreSQL (isolated Docker schema) + the Rust CLI.
#
# PostgreSQL uses an isolated schema in the Docker test database.
# Everything on disk lives in a fresh temporary directory:
#   - server blob storage, server log
#   - HOME for the CLI (credentials file), FULLREPO_NO_KEYRING=1 (never touches the keychain)
# Nothing touches the user's databases, ~/.fullrepo or the OS keychain.
#
# Usage: cli/e2e/run.sh            (builds the server and the CLI if needed)
# Env:   KEEP=1  keep the temp dir;  PSQL=cli/e2e/docker-psql.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
CLI_DIR="$(cd "$HERE/.." && pwd)"
PSQL="${PSQL:-$HERE/docker-psql.sh}"
DEFAULT_DATABASE_URL="postgres://fullrepo_user@localhost:55432/fullrepo_rs_test"
source "$HERE/docker-postgres.sh"
PG_SCHEMA=""
export PATH="$HOME/.cargo/bin:$PATH"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-e2e.XXXXXX")"
SERVER_PID=""
IDP_PID=""
PASSED=()
FAILED=0

log() { printf '\n\033[1m== %s\033[0m\n' "$*" >&2; }
ok() { PASSED+=("$1"); printf '  \033[32mPASS\033[0m %s\n' "$1" >&2; }
die() { printf '  \033[31mFAIL\033[0m %s\n' "$*" >&2; FAILED=1; exit 1; }

free_port() {
  python3 -c 'import socket
while True:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
        if port not in (5436, 8081):
            print(port)
            break'
}

cleanup() {
  local rc=$?
  set +e
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID"; wait "$SERVER_PID" 2>/dev/null
  fi
  if [ -n "$IDP_PID" ]; then kill "$IDP_PID" 2>/dev/null; fi
  if [ -n "$PG_SCHEMA" ]; then
    drop_test_schema >/dev/null 2>&1 || echo "Could not clean up test schema $PG_SCHEMA" >&2
  fi
  if [ $rc -ne 0 ] || [ $FAILED -ne 0 ]; then
    echo "---- last 60 lines of server log ----" >&2
    tail -n 60 "$WORK/server.log" 2>/dev/null >&2
  fi
  if [ "${KEEP:-0}" = "1" ]; then
    echo "kept $WORK" >&2
  else
    rm -rf "$WORK"
  fi
  if [ $rc -eq 0 ]; then
    printf '\n\033[32mE2E OK\033[0m (%d scenarios)\n' "${#PASSED[@]}" >&2
    for p in "${PASSED[@]}"; do echo "  - $p" >&2; done
  else
    printf '\n\033[31mE2E FAILED\033[0m (exit %d)\n' "$rc" >&2
  fi
  exit $rc
}
trap cleanup EXIT INT TERM

# ------------------------------------------------------------------------------------------
log "build"
(cd "$CLI_DIR" && cargo build --release -q -p fullrepo-cli)
BIN="$CLI_DIR/target/release/fullrepo"
(cd "$CLI_DIR" && cargo build --release -q -p fullrepo-server)

# ------------------------------------------------------------------------------------------
log "postgres (isolated schema)"
if [ -z "${E2E_DATABASE_URL:-}" ]; then
  ensure_test_postgres
  E2E_DATABASE_URL="$DEFAULT_DATABASE_URL"
fi
read -r DB_USER DB_HOST DB_PORT DB_NAME < <(python3 - "$E2E_DATABASE_URL" <<'DB'
from urllib.parse import urlsplit
import sys

url = urlsplit(sys.argv[1])
if (url.scheme not in ("postgres", "postgresql") or url.hostname not in ("localhost", "127.0.0.1")
      or url.port != 55432 or url.path != "/fullrepo_rs_test" or url.query
      or url.password or url.username != "fullrepo_user"):
  raise SystemExit("E2E_DATABASE_URL requires the localhost fullrepo_rs_test database at port 55432")
print(url.username, url.hostname, url.port, url.path[1:])
DB
)
schema="fullrepo_e2e_$(uuidgen | tr '[:upper:]-' '[:lower:]_')"
create_test_schema "$schema"
PG_SCHEMA="$schema"
# Keep application tables in the test schema and make the shared pg_trgm operators visible.
SERVER_DB="$E2E_DATABASE_URL?options=-csearch_path%3D$PG_SCHEMA%2Cpublic"

log "fake identity provider"
IDP_PORT="$(free_port)"
python3 "$(dirname "${BASH_SOURCE[0]}")/fake_idp.py" "$IDP_PORT" e2e@example.com &
IDP_PID=$!
for i in $(seq 1 50); do
  [ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$IDP_PORT/realms/iso/protocol/openid-connect/certs" || true)" = 200 ] && break
  sleep 0.1
done

log "server"
PORT="$(free_port)"
URL="http://localhost:$PORT"
FULLREPO_PORT="$PORT" \
FULLREPO_DATABASE_URL="$SERVER_DB" \
FULLREPO_BLOB_PATH="$WORK/blobs" \
FULLREPO_AUTH_ISSUER="http://127.0.0.1:$IDP_PORT/realms/iso" \
FULLREPO_PUBLIC_BASE_URL="$URL" \
FULLREPO_AUTH_COOKIE_SECURE=false \
    "$CLI_DIR/target/release/fullrepo-server" >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
for i in $(seq 1 120); do
  code="$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/auth/self" || true)"
  [ "$code" = "401" ] && break
  kill -0 "$SERVER_PID" 2>/dev/null || die "server exited during start-up"
  sleep 1
done
[ "$code" = "401" ] || die "server did not come up"
[ "$(curl -fsS "$URL/healthz")" = ok ] || die "health endpoint"
[ "$("$PSQL" "$SERVER_DB" -XAtq -v ON_ERROR_STOP=1 \
  -c "SELECT to_regclass('$PG_SCHEMA.fullrepo_search_blobs') IS NOT NULL")" = t ] \
  || die "search migration did not create its table in the isolated schema"
ok "isolated schema migrates with shared pg_trgm installed"
echo "  server on $URL (pid $SERVER_PID)" >&2

# ------------------------------------------------------------------------------------------
log "account, repositories, token"
EMAIL="e2e@example.com"
jpost() { # url bearer json
  curl -sf -X POST "$1" -H "Authorization: Bearer $2" -H 'Content-Type: application/json' -d "$3"
}
JWT="$(curl -sf "http://127.0.0.1:$IDP_PORT/mint" | jq -r .access_token)"
[ -n "$JWT" ] && [ "$JWT" != null ] || die "could not obtain an SSO access token"
for r in e2e e2erel; do
  jpost "$URL/api/repositories" "$JWT" \
    "{\"name\":\"$r\",\"privateRepo\":true,\"defaultBranch\":\"main\"}" >/dev/null \
    || die "create repo $r"
done
TOKEN="$(jpost "$URL/api/auth/tokens" "$JWT" '{"tokenName":"e2e-cli","expiresInDays":1}' | jq -r .rawToken)"
[ -n "$TOKEN" ] && [ "$TOKEN" != null ] || die "token creation failed"

# CLI environment: private HOME, no keychain, no env token (login stores the credential).
export HOME="$WORK/home"
mkdir -p "$HOME"
export FULLREPO_NO_KEYRING=1
unset FULLREPO_TOKEN FULLREPO_EMAIL
cd "$WORK"

cv() { local d="$1"; shift; (cd "$d" && "$BIN" "$@"); }
# expect_fail <code> <dir> <args...>: runs, asserts exit code, stderr in $WORK/err
expect_fail() {
  local want="$1" d="$2"; shift 2
  set +e
  (cd "$d" && "$BIN" "$@") >"$WORK/out" 2>"$WORK/err"
  local got=$?
  set -e
  [ "$got" = "$want" ] || { cat "$WORK/out" "$WORK/err" >&2; die "expected exit $want from '$*', got $got"; }
}
commit_json() { local d="$1" id="$2"; cat "$d/.fullrepo/commits/$id.json" 2>/dev/null || cat "$d/.fullrepo/commits/$id"; }
nobjects() { find "$1/.fullrepo/objects" -type f ! -name '.tmp-*' | wc -l | tr -d ' '; }

# ------------------------------------------------------------------------------------------
log "login"
expect_fail 1 "$WORK" login "http://127.0.0.1:1"
grep -qi "network error" "$WORK/err" || die "unreachable server not reported: $(cat "$WORK/err")"
"$BIN" login "$URL/" --no-browser >"$WORK/out" 2>"$WORK/err" || { cat "$WORK/err" >&2; die "device login failed"; }
grep -q "E2E-CODE" "$WORK/err" || die "device user code not shown"
grep -q "Login successful" "$WORK/out" || die "login output"
CRED="$HOME/.fullrepo/credentials.json"
[ "$(stat -f '%Lp' "$CRED" 2>/dev/null || stat -c '%a' "$CRED")" = "600" ] || die "credentials file not 0600"
grep -q '"fr_' "$CRED" || grep -q 'fr_' "$CRED" || die "token should be in the file when the keychain is disabled"
ok "login (device flow, credential stored 0600, keychain untouched)"

# ------------------------------------------------------------------------------------------
log "clone empty repository"
cv "$WORK" clone "$URL" e2e A 2>"$WORK/err" >/dev/null
grep -q "empty repository" "$WORK/err" || die "expected empty-repo warning"
[ -f A/.fullrepo/remote.json ] || die "remote.json missing"
[ "$(jq -r .repoKey A/.fullrepo/remote.json)" = "e2e" ] || die "remote.json repoKey"
cv A remote-handshake | grep -q "push=true" || die "handshake"
mkdir -p notempty && echo x >notempty/f
expect_fail 1 "$WORK" clone "$URL" e2e notempty
grep -q "not an empty directory" "$WORK/err" || die "non-empty dir message"
ok "clone of an empty repo; handshake; clone into non-empty dir refused"

# ------------------------------------------------------------------------------------------
log "commit + push, second clone"
mkdir -p A/src
printf 'line1\nline2\nline3\n' >A/shared.txt
printf 'alpha\n' >A/src/a.txt
printf 'beta\n' >A/src/b.txt
for i in $(seq 1 30); do echo "file $i" >"A/src/many_$i.txt"; done
cv A add . >/dev/null
cv A commit -m "initial" >/dev/null
cv A push >"$WORK/out" 2>"$WORK/err"
grep -q "\[new branch\]" "$WORK/out" || die "push output: $(cat "$WORK/out" "$WORK/err")"
id="$(sed -n 's/.*New HEAD commit: \([0-9a-f]*\).*/\1/p' "$WORK/out" | tail -1)"
[ "$id" = "$(cat A/.fullrepo/refs/heads/main)" ] || die "push output has no full HEAD id"
cv A tag v1.0.0 -m "test module release" >/dev/null
tag="$(curl -fsS -u "$EMAIL:$TOKEN" "$URL/api/repositories/e2e/sync/refs" | jq -r '.tags["v1.0.0"]')"
[ "$tag" = "$id" ] || die "the CLI tag did not reach the server"
expect_fail 1 A tag v1.0.0 -m "duplicate"
cv A tag -d v1.0.0 >/dev/null
expect_fail 1 A tag -d v1.0.0
cv "$WORK" clone "$URL" e2e B >/dev/null 2>&1
diff -r -x .fullrepo A B >/dev/null || die "clone B differs from A"
[ "$(cat B/.fullrepo/refs/heads/main)" = "$(cat A/.fullrepo/refs/heads/main)" ] || die "B head differs"
cv B fsck -q
cv B branch -r | grep -q "origin/main" || die "branch -r"
cv B branch -a | grep -q "remotes/origin/main" || die "branch -a"
cv A push | grep -q "Everything up-to-date" || die "second push should be up to date"
ok "commit+push; second clone identical (files, head, fsck); branch -r/-a; idempotent push"

# ------------------------------------------------------------------------------------------
log "fetch downloads only missing objects"
echo "new content" >A/src/new.txt
cv A add -A >/dev/null && cv A commit -m "one new file" >/dev/null && cv A push >/dev/null 2>&1
before="$(nobjects B)"
cv B fetch >"$WORK/out" 2>"$WORK/err"
grep -q "Downloading 1 object(s)" "$WORK/err" || die "fetch should download exactly 1 object: $(cat "$WORK/err")"
after="$(nobjects B)"
[ $((after - before)) -eq 1 ] || die "object count grew by $((after - before)), expected 1"
cv B fetch | grep -q "Already up to date" || die "second fetch should be a no-op"
grep -q "origin/main" "$WORK/out" || die "fetch output"
cv B reset --mixed origin/main | grep -q '^Mixed reset' || die "deploy/push.sh cannot detect mixed reset"
[ ! -e B/src/new.txt ] || die "mixed reset modified the working tree"
cv B reset --hard origin/main >/dev/null
[ "$(cat B/src/new.txt)" = "new content" ] || die "reset --hard origin/main"
ok "fetch: 1 new blob of 34 downloaded, no-op refetch, reset --hard origin/main"

# ------------------------------------------------------------------------------------------
log "divergent commits -> non-fast-forward -> pull (3-way merge) -> push"
printf 'line1 changed by A\nline2\nline3\n' >A/shared.txt
cv A add -A >/dev/null && cv A commit -m "A edits line1" >/dev/null && cv A push >/dev/null 2>&1
printf 'beta changed by B\n' >B/src/b.txt
cv B add -A >/dev/null && cv B commit -m "B edits b.txt" >/dev/null
expect_fail 1 B push
grep -q "fetch/pull first" "$WORK/err" || die "non-fast-forward message: $(cat "$WORK/err")"
cv B pull >"$WORK/out" 2>&1 || die "pull failed: $(cat "$WORK/out")"
grep -q "three-way" "$WORK/out" || die "expected a true merge: $(cat "$WORK/out")"
MERGE="$(cat B/.fullrepo/refs/heads/main)"
commit_json B "$MERGE" | jq -e '.mergeParent != null' >/dev/null || die "merge commit lacks mergeParent"
[ "$(head -1 B/shared.txt)" = "line1 changed by A" ] && [ "$(cat B/src/b.txt)" = "beta changed by B" ] || die "merge result"
cv B push >/dev/null 2>&1 || die "push after merge"
cv A pull >"$WORK/out" 2>&1
grep -q "Fast-forward" "$WORK/out" || die "A pull should fast-forward: $(cat "$WORK/out")"
[ "$(cat A/.fullrepo/refs/heads/main)" = "$MERGE" ] || die "A head != merge commit"
commit_json A "$MERGE" | jq -e --arg p "$(commit_json B "$MERGE" | jq -r .mergeParent)" '.mergeParent == $p' >/dev/null \
  || die "mergeParent did not round-trip"
cv A fsck -q
ok "non-fast-forward rejected ('fetch/pull first'); pull made a 3-way merge commit; push; mergeParent round-trips to A"

# ------------------------------------------------------------------------------------------
log "conflicting change -> add + merge --continue"
printf 'line1 changed by A\nline2 by A\nline3\n' >A/shared.txt
cv A add -A >/dev/null && cv A commit -m "A edits line2" >/dev/null && cv A push >/dev/null 2>&1
printf 'line1 changed by A\nline2 by B\nline3\n' >B/shared.txt
cv B add -A >/dev/null && cv B commit -m "B edits line2" >/dev/null
expect_fail 1 B push
expect_fail 1 B pull
grep -q "CONFLICT (content): shared.txt" "$WORK/out" || die "expected content conflict: $(cat "$WORK/out")"
grep -q '^<<<<<<<' B/shared.txt && grep -q '^>>>>>>>' B/shared.txt || die "conflict markers missing"
expect_fail 1 B push # merge in progress
printf 'line1 changed by A\nline2 by A and B\nline3\n' >B/shared.txt
cv B add shared.txt >/dev/null
cv B merge --continue >/dev/null
RES="$(cat B/.fullrepo/refs/heads/main)"
commit_json B "$RES" | jq -e '.mergeParent != null' >/dev/null || die "resolved merge lacks mergeParent"
cv B push >/dev/null 2>&1 || die "push of resolved merge"
cv A pull >/dev/null 2>&1
[ "$(sed -n 2p A/shared.txt)" = "line2 by A and B" ] || die "resolution not received by A"
[ "$(cat A/.fullrepo/refs/heads/main)" = "$RES" ] || die "A head != resolved merge"
ok "conflict reported with markers; push blocked during merge; add + merge --continue; resolution round-trips"

# ------------------------------------------------------------------------------------------
log "large file (60 MB) push/clone with hash verification"
head -c $((60 * 1024 * 1024)) /dev/urandom >A/big.bin
SUM="$(shasum -a 256 A/big.bin | cut -d' ' -f1)"
cv A add big.bin >/dev/null && cv A commit -m "big file" >/dev/null
t0=$(date +%s)
cv A push >/dev/null 2>&1 || die "push of big file"
t1=$(date +%s)
cv "$WORK" clone "$URL" e2e C >/dev/null 2>&1 || die "clone with big file"
t2=$(date +%s)
[ "$(shasum -a 256 C/big.bin | cut -d' ' -f1)" = "$SUM" ] || die "big file hash mismatch after clone"
[ -f "C/.fullrepo/objects/${SUM:0:2}/${SUM:2}" ] || die "blob not stored under its sha256"
cv C fsck -q
ok "60 MB file: push $((t1 - t0))s, clone $((t2 - t1))s, sha256 identical, fsck clean"

# ------------------------------------------------------------------------------------------
log "lock is held by network commands"
touch B/.fullrepo/index.lock
expect_fail 1 B fetch
grep -q "index.lock exists" "$WORK/err" || die "lock message"
rm B/.fullrepo/index.lock
cv B fetch >/dev/null 2>&1
[ ! -e B/.fullrepo/index.lock ] || die "lock not released"
ok "fetch refuses while .fullrepo/index.lock exists and releases it afterwards"

# ------------------------------------------------------------------------------------------
log "releases"
# Server rules: a release snapshots the default-branch head; while release mode is on, pushes
# to the default branch are refused (403); turning release mode off deletes all releases.
cv "$WORK" clone "$URL" e2erel R >/dev/null 2>&1
echo "v1" >R/version.txt
cv R add -A >/dev/null && cv R commit -m "v1" >/dev/null && cv R push >/dev/null 2>&1
V1="$(cat R/.fullrepo/refs/heads/main)"
curl -sf -X PUT "$URL/api/repositories/e2erel/settings" -H "Authorization: Bearer $JWT" \
  -H 'Content-Type: application/json' -d '{"releaseEnabled":true}' >/dev/null || die "enable releases"
jpost "$URL/api/repositories/e2erel/releases" "$JWT" '{"version":"1.0.0","message":"first"}' >/dev/null || die "create release 1.0.0"
echo "v2" >R/version.txt
cv R add -A >/dev/null && cv R commit -m "v2 (local only)" >/dev/null
expect_fail 1 R push
grep -q "403" "$WORK/err" || die "push to default branch in release mode should be 403: $(cat "$WORK/err")"
cv "$WORK" clone --release latest "$URL" e2erel D >"$WORK/out" 2>&1 || die "clone --release: $(cat "$WORK/out")"
[ "$(cat D/version.txt)" = "v1" ] || die "clone --release content"
[ "$(cat D/.fullrepo/HEAD)" = "$V1" ] || die "clone --release should detach at the snapshot"
cv R revert --release 1.0.0 >"$WORK/out" 2>&1 || die "revert --release: $(cat "$WORK/out")"
[ "$(cat R/version.txt)" = "v1" ] && [ "$(cat R/.fullrepo/HEAD)" = "$V1" ] || die "revert content"
cv R checkout main >/dev/null
[ "$(cat R/version.txt)" = "v2" ] || die "back on main"
cv R pull --release latest >/dev/null 2>&1 || die "pull --release latest"
[ "$(cat R/version.txt)" = "v1" ] || die "pull --release latest content"
expect_fail 1 R revert --release 9.9.9
grep -q "not found (404)" "$WORK/err" || die "unknown release should be a 404: $(cat "$WORK/err")"
ok "releases: push refused in release mode (403); clone --release latest, revert --release 1.0.0, pull --release latest (detached); unknown release fails"

log "env-var credentials override (CI)"
FULLREPO_TOKEN="$TOKEN" FULLREPO_EMAIL="$EMAIL" HOME="$WORK/home2" "$BIN" clone "$URL" e2e E >"$WORK/out" 2>&1 \
  || die "clone with env credentials: $(cat "$WORK/out")"
[ ! -e "$WORK/home2/.fullrepo" ] || die "env credentials must not be persisted"
ok "FULLREPO_TOKEN/FULLREPO_EMAIL work without a stored credential"

echo "  path traversal from a malicious server: covered by crates/fullrepo-remote/tests/flows.rs::server_sending_bad_paths_or_incomplete_history_is_rejected" >&2
