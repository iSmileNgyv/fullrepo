#!/usr/bin/env bash
# S3.1 end-to-end: the real `fr agent` (release build) against a real server with runners and native
# sessions on, a fake identity provider and the Docker test PostgreSQL (isolated schema). An AI client
# is simulated with MCP calls over HTTP. Everything lives in a fresh temporary directory, including
# HOME (so `fr agent autostart` writes there) and the agent's state; nothing else is touched.
#
# Usage: cli/e2e/agent.sh     Env: KEEP=1 keeps the temporary directory; SKIP_BUILD=1;
#        FULLREPO_TEST_PG_CONTAINER and PSQL for another test PostgreSQL container.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
CLI_DIR="$(cd "$HERE/.." && pwd)"
PSQL="${PSQL:-$HERE/docker-psql.sh}"
DEFAULT_DATABASE_URL="postgres://fullrepo_user@localhost:55432/fullrepo_rs_test"
source "$HERE/docker-postgres.sh"
PG_SCHEMA=""
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-agent-e2e.XXXXXX")"
WORK="$(cd "$WORK" && pwd -P)"
SERVER_PID=""; IDP_PID=""; FAILED=0; PASSED=(); AGENT="$WORK/home/.fullrepo-agent"

log() { printf '\n== %s\n' "$*" >&2; }
ok() { PASSED+=("$1"); printf '  PASS %s\n' "$1" >&2; }
die() { printf '  FAIL %s\n' "$*" >&2; FAILED=1; exit 1; }
mode() { stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }   # GNU first: GNU stat -f is something else
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }

cleanup() {
  local rc=$?
  set +e
  [ -n "${FR:-}" ] && FULLREPO_AGENT_HOME="$AGENT" "$FR" agent stop >/dev/null 2>&1
  [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null && wait "$SERVER_PID" 2>/dev/null
  [ -n "$IDP_PID" ] && kill "$IDP_PID" 2>/dev/null
  [ -n "$PG_SCHEMA" ] && drop_test_schema >/dev/null 2>&1
  if [ $rc -ne 0 ] || [ $FAILED -ne 0 ]; then
    echo "---- server log ----" >&2; tail -n 40 "$WORK/server.log" 2>/dev/null >&2
    echo "---- agent log ----" >&2; tail -n 40 "$WORK/agent/agent.log" 2>/dev/null >&2
  fi
  [ "${KEEP:-0}" = 1 ] && echo "kept $WORK" >&2 || rm -rf "$WORK"
  [ $rc -eq 0 ] && { printf '\nAGENT E2E OK (%d)\n' "${#PASSED[@]}" >&2; printf '  - %s\n' "${PASSED[@]}" >&2; }
  exit $rc
}
trap cleanup EXIT INT TERM

log "build"
# SKIP_BUILD=1: use binaries built beforehand (an isolated test host without network).
[ -n "${SKIP_BUILD:-}" ] || (cd "$CLI_DIR" && cargo build --release -q -p fullrepo-cli -p fullrepo-server)
FR="$CLI_DIR/target/release/fr"

log "postgres, identity provider, server"
ensure_test_postgres
E2E_DATABASE_URL="$DEFAULT_DATABASE_URL"
PG_SCHEMA="fullrepo_agent_e2e_$(uuidgen | tr '[:upper:]-' '[:lower:]_')"
create_test_schema "$PG_SCHEMA"
IDP_PORT="$(free_port)"
python3 "$HERE/fake_idp.py" "$IDP_PORT" agent@example.com & IDP_PID=$!
for _ in $(seq 1 50); do curl -sf -o /dev/null "http://127.0.0.1:$IDP_PORT/realms/iso/protocol/openid-connect/certs" && break; sleep 0.1; done
PORT="$(free_port)"; URL="http://localhost:$PORT"
FULLREPO_PORT="$PORT" FULLREPO_DATABASE_URL="$E2E_DATABASE_URL?options=-csearch_path%3D$PG_SCHEMA%2Cpublic" \
FULLREPO_BLOB_PATH="$WORK/blobs" FULLREPO_AUTH_ISSUER="http://127.0.0.1:$IDP_PORT/realms/iso" \
FULLREPO_PUBLIC_BASE_URL="$URL" FULLREPO_AUTH_COOKIE_SECURE=false \
FULLREPO_RUNNERS_ENABLED=true FULLREPO_RUNNERS_SIGNING_KEY="$(openssl rand -base64 32)" \
FULLREPO_RUNNERS_NATIVE_ENABLED=true \
  "$CLI_DIR/target/release/fullrepo-server" >"$WORK/server.log" 2>&1 & SERVER_PID=$!
for _ in $(seq 1 120); do
  [ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/auth/self" || true)" = 401 ] && break
  kill -0 "$SERVER_PID" 2>/dev/null || die "server exited"; sleep 0.5
done

JWT="$(curl -sf "http://127.0.0.1:$IDP_PORT/mint" | jq -r .access_token)"
curl -sf -X POST "$URL/api/repositories" -H "Authorization: Bearer $JWT" -H 'Content-Type: application/json' \
  -d '{"name":"app","privateRepo":true,"defaultBranch":"main"}' >/dev/null || die "create repository"
AI="$(curl -s -X POST "$URL/api/auth/tokens" -H "Authorization: Bearer $JWT" -H 'Content-Type: application/json' \
  -d '{"tokenName":"agent e2e ai","kind":"ai"}' | tee "$WORK/token.json" | jq -r .rawToken)"
[ -n "$AI" ] && [ "$AI" != null ] || die "AI token"
mcp() { # tool json-arguments -> structuredContent (fails on isError)
  local answer
  answer="$(curl -sf -X POST "$URL/mcp" -H "Authorization: Bearer $AI" -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2}}")"
  [ "$(jq -r .result.isError <<<"$answer")" = false ] || { echo "$answer (arguments: $2)" >&2; die "$1"; }
  jq -c .result.structuredContent <<<"$answer"
}
wait_exec() { # execution id -> final state
  local state
  for _ in $(seq 1 20); do
    state="$(mcp get_execution "{\"repo\":\"app\",\"executionId\":\"$1\",\"waitSeconds\":5}")"
    [ "$(jq -r .status <<<"$state")" != running ] && { echo "$state"; return; }
  done
  die "execution $1 did not end"
}

export HOME="$WORK/home"; mkdir -p "$HOME"
export FULLREPO_NO_KEYRING=1
PROJECT="$WORK/projects/app"; mkdir -p "$PROJECT/src"
echo 'print("native")' >"$PROJECT/src/main.py"

log "setup, share, start"
"$FR" agent status | grep -q "not set up" || die "status before setup"
"$FR" agent setup --server "$URL" --repository app --name e2e-device --no-browser >"$WORK/out" 2>"$WORK/err" \
  || { cat "$WORK/out" "$WORK/err" >&2; die "setup"; }
grep -q E2E-CODE "$WORK/err" || die "the sign-in code was not shown"
[ "$(mode "$AGENT")" = 700 ] || die "state directory not 0700"
[ "$(mode "$AGENT/identity.key")" = 600 ] || die "key not 0600"
ok "setup through the device sign-in; key 0600 in a 0700 directory"
"$FR" agent share "$PROJECT" --repository app >"$WORK/out" || die "share"
grep -q "native commands: off" "$WORK/out" || die "commands should be off by default"
"$FR" agent share "$PROJECT" --repository app --allow-pty >"$WORK/out" || die "share with commands"
grep -q "not a sandbox" "$WORK/out" || die "no warning when commands are allowed"
"$FR" agent share "$HOME" --repository app >/dev/null 2>&1 && die "the home directory was shared"
ok "share: commands off by default, warning when on, home directory refused"
"$FR" agent start >"$WORK/out" || die "start"
"$FR" agent start | grep -q "already running" || die "second start"
running="$("$FR" agent status --json)"
[ "$(jq -r .running <<<"$running")" = true ] || die "status: $running"
[ "$(jq -r '.projects[0].exec' <<<"$running")" = true ] || die "status projects: $running"
ok "start in the background; status"

log "an AI client uses the device"
for _ in $(seq 1 50); do
  devices="$(mcp list_runners '{"repo":"app"}')"
  [ "$(jq -r '.runners[0].status' <<<"$devices")" = online ] && break; sleep 0.2
done
DEVICE="$(jq -r '.runners[0].id' <<<"$devices")"
[ "$(jq -r '.runners[0].kind' <<<"$devices")" = native ] || die "kind: $devices"
[ "$(jq -r '.runners[0].projects[0].name' <<<"$devices")" = app ] || die "projects: $devices"
SESSION="$(mcp create_workspace "{\"repo\":\"app\",\"runnerId\":\"$DEVICE\",\"project\":\"app\"}" | jq -r .id)"
SESSION_ARGS="{\"repo\":\"app\",\"workspaceId\":\"$SESSION\"}"
for _ in $(seq 1 25); do
  [ "$(mcp get_workspace "$SESSION_ARGS" | jq -r .status)" = ready ] && break; sleep 0.2
done
EXEC="$(mcp start_execution "{\"repo\":\"app\",\"workspaceId\":\"$SESSION\",\"command\":\"python3 src/main.py; uname -s; pwd\"}" | jq -r .id)"
state="$(wait_exec "$EXEC")"
[ "$(jq -r .exitCode <<<"$state")" = 0 ] || die "command: $state"
tail="$(jq -r .logTail <<<"$state")"
grep -q native <<<"$tail" && grep -q "$PROJECT" <<<"$tail" || die "output: $tail"
echo "  $(jq -c '{status,exitCode,logTail}' <<<"$state")" >&2
ok "discovery, session on the shared directory, a native command through the real fr binary"

log "agent killed, started again: the command went on"
EXEC="$(mcp start_execution "{\"repo\":\"app\",\"workspaceId\":\"$SESSION\",\"command\":\"sleep 3; echo survived >> survived.txt; echo survived\"}" | jq -r .id)"
sleep 1
kill -9 "$(jq -r .pid <<<"$("$FR" agent status --json)")"
sleep 3
"$FR" agent start >/dev/null || die "restart"
state="$(wait_exec "$EXEC")"
[ "$(jq -r .recovered <<<"$state")" = true ] && [ "$(jq -r .status <<<"$state")" = completed ] || die "recovery: $state"
[ "$(wc -l <"$PROJECT/survived.txt" | tr -d ' ')" = 1 ] || die "the command ran more than once"
echo "  $(jq -c '{status,exitCode,recovered,logTail}' <<<"$state")" >&2
ok "kill -9 of the agent: command continued, recovered, ran once"

log "stop interrupts; end-sessions; unshare; autostart"
EXEC="$(mcp start_execution "{\"repo\":\"app\",\"workspaceId\":\"$SESSION\",\"command\":\"sleep 60\"}" | jq -r .id)"
sleep 1
"$FR" agent stop | grep -q stopped || die "stop"
[ "$("$FR" agent status --json | jq -r .running)" = false ] || die "still running after stop"
"$FR" agent start >/dev/null
state="$(wait_exec "$EXEC")"
[ "$(jq -r .status <<<"$state")" = interrupted ] || die "after stop: $state"
ok "stop: the running command is reported interrupted after the next start"
EXEC="$(mcp start_execution "{\"repo\":\"app\",\"workspaceId\":\"$SESSION\",\"command\":\"sleep 60\"}" | jq -r .id)"
sleep 1
"$FR" agent end-sessions >/dev/null
state="$(wait_exec "$EXEC")"
[ "$(jq -r .status <<<"$state")" = cancelled ] || die "after end-sessions: $state"
ok "end-sessions: the command is cancelled on the device"
"$FR" agent unshare app >/dev/null
for _ in $(seq 1 75); do
  [ "$(mcp list_runners '{"repo":"app"}' | jq '.runners[0].projects | length')" = 0 ] && break; sleep 0.2
done
[ "$(mcp list_runners '{"repo":"app"}' | jq '.runners[0].projects | length')" = 0 ] || die "unshare not reported"
[ -f "$PROJECT/src/main.py" ] || die "files removed"
ok "unshare: no longer offered; files untouched"
msg="$("$FR" agent autostart on)"
case "$(uname -s)" in
  Darwin) [ -f "$HOME/Library/LaunchAgents/net.fullrepo.agent.plist" ] || die "no LaunchAgent: $msg";;
  Linux) [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/fullrepo-agent.service" ] || die "no unit: $msg";;
esac
"$FR" agent autostart off >/dev/null
[ "$("$FR" agent status --json | jq -r .autostart)" = null ] || die "autostart still on"
ok "autostart on/off (in the temporary HOME)"
"$FR" agent stop >/dev/null
