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
  if [ -n "$IDP_PID" ]; then kill "$IDP_PID" 2>/dev/null; fi
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID"; wait "$SERVER_PID" 2>/dev/null
  fi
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
"$PSQL" "$E2E_DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -c "CREATE SCHEMA $schema"
PG_SCHEMA="$schema"
SERVER_DB="$E2E_DATABASE_URL?options=-csearch_path%3D$PG_SCHEMA"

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
    "$CLI_DIR/target/release/fullrepo-server" >"$WORK/server.log" 2>&1 &
SERVER_PID=$!
for i in $(seq 1 120); do
  code="$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/auth/self" || true)"
  [ "$code" = "401" ] && break
  kill -0 "$SERVER_PID" 2>/dev/null || die "server exited during start-up"
  sleep 1
done
[ "$code" = "401" ] || die "server did not come up"
echo "  server on $URL (pid $SERVER_PID)" >&2

# ------------------------------------------------------------------------------------------
log "account, repositories, token"
EMAIL="e2e@example.com"
jpost() { # url bearer json
  curl -sf -X POST "$1" -H "Authorization: Bearer $2" -H 'Content-Type: application/json' -d "$3"
}
JWT="$(curl -sf "http://127.0.0.1:$IDP_PORT/mint" | jq -r .access_token)"
[ -n "$JWT" ] && [ "$JWT" != null ] || die "could not obtain an SSO access token"
for r in e2e; do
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
log "benchmark"
cv . login "$URL" --no-browser >/dev/null 2>&1
mkdir A && cv A init >/dev/null && cv A remote-config --url "$URL" --repo e2e >/dev/null
python3 -I - "$WORK/A" <<'PY'
import os, sys
root=sys.argv[1]; seed=os.urandom(20480)
for i in range(20000):
    d=os.path.join(root,'d%03d/s%02d'%(i//1000,(i//100)%10)); os.makedirs(d,exist_ok=True)
    open(os.path.join(d,'f%05d.txt'%i),'wb').write(b'%d\n'%i+seed[(i*7919)%10240:(i*7919)%10240+10240])
PY
cv A add -A >/dev/null; cv A commit -m big >/dev/null
tm() { local label=$1; shift; local s=$(python3 -c 'import time;print(time.time())'); /usr/bin/time -p "$@" >/dev/null 2>"$WORK/t"; local e=$(python3 -c 'import time;print(time.time())'); printf "%-36s wall %6.2fs   cli user %5ss sys %5ss\n" "$label" "$(python3 -c "print($e-$s)")" "$(awk '/user/{print $2}' $WORK/t)" "$(awk '/sys/{print $2}' $WORK/t)"; }
python3 -I - "$SERVER_PID" "$BIN" <<'PYBENCH'
import ctypes
import os
import subprocess
import sys
import time

pid = int(sys.argv[1])
libproc = ctypes.CDLL("libproc.dylib", use_errno=True) if sys.platform == "darwin" else None

def rss():
    if libproc:
        # rusage_info_v0 begins with a 16-byte UUID followed by uint64 fields.
        fields = (ctypes.c_uint64 * 12)()
        return fields[8] // 1024 if libproc.proc_pid_rusage(pid, 0, ctypes.byref(fields)) == 0 else None
    try:
        with open(f"/proc/{pid}/status") as status:
            for line in status:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except OSError:
        return None

idle = rss()
peak = idle or 0
start = time.monotonic()
with subprocess.Popen([sys.argv[2], "push"], cwd="A", stdout=subprocess.DEVNULL) as push:
    while push.poll() is None:
        peak = max(peak, rss() or 0)
        time.sleep(0.05)
    if push.returncode:
        raise SystemExit(push.returncode)
print(f"push 20k files                       wall {time.monotonic() - start:6.2f}s")
print(f"server RSS (KiB)                     idle={idle} peak_push={peak or None}")
PYBENCH
tm "clone 20k files" "$BIN" clone "$URL" e2e B
python3 -I -c "
import os
for i in range(100): open('$WORK/A/d%03d/s00/f%05d.txt'%(i%20,(i%20)*1000+i%100),'ab').write(b'edit\n')"
cv A add -A >/dev/null; cv A commit -m edit100 >/dev/null
tm "push 100 changed files" sh -c "cd A && $BIN push"
tm "pull 100 changed files" sh -c "cd B && $BIN pull"
tm "fetch, nothing new" sh -c "cd B && $BIN fetch"
tm "push, nothing new" sh -c "cd A && $BIN push"
du -sh "$WORK/blobs" | sed 's/^/  server blobs: /'
"$PSQL" "$SERVER_DB" -Atc "select count(*) from fullrepo_blobs" | sed 's/^/  blob rows: /'
ok "benchmark"
