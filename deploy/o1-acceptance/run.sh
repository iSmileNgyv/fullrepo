#!/usr/bin/env bash
# O1 independent LOCAL acceptance: real fullrepo-server (this branch) + the released agent `fr` 0.3.0
# (installed binary, FR=...) + fake identity provider + a throwaway database in the Docker test PostgreSQL.
# Everything (HOME, agent state, blobs, projects) lives in one temporary directory. No production host.
# Usage: deploy/o1-acceptance/run.sh        Env: FR=path to fr 0.3.0 (default ~/.local/bin/fr), SKIP_BUILD=1, KEEP=1
set -uo pipefail
REPO="$(cd "$(dirname "$0")/../.." && pwd)"; CLI="$REPO/cli"; E2E="$CLI/e2e"
FR_SRC="${FR:-$HOME/.local/bin/fr}"
SRV="$CLI/target/release/fullrepo-server"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/o1-acc.XXXXXX")"; WORK="$(cd "$WORK" && pwd -P)"
DB="fullrepo_o1_acc_$(date +%s)_$RANDOM"
PG="docker exec -i fullrepo-test-pg psql -XAtq -U fullrepo_user -v ON_ERROR_STOP=1"
RESULTS=(); SERVER_PID=""; IDP_PID=""
log() { printf '\n== %s\n' "$*"; }
check() { # PASS|FAIL name observed
  RESULTS+=("$1|$2"); printf '  %s  %s\n      observed: %s\n' "$1" "$2" "${3:-}"; }
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
cleanup() {
  set +e
  FR_HOME_RUN stop >/dev/null 2>&1
  [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
  [ -n "$IDP_PID" ] && kill "$IDP_PID" 2>/dev/null
  $PG -d postgres -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" >/dev/null 2>&1
  [ "${KEEP:-0}" = 1 ] && echo "kept $WORK" || rm -rf "$WORK"
}
trap cleanup EXIT
export HOME="$WORK/home"; mkdir -p "$HOME"; export FULLREPO_NO_KEYRING=1
FR="$WORK/fr"; cp "$FR_SRC" "$FR"
FR_HOME_RUN() { "$FR" agent "$@"; }
echo "agent: $("$FR" --version)   server: $(git -C "$REPO" rev-parse --short HEAD) $(git -C "$REPO" branch --show-current)"
echo "date: $(date -u +%FT%TZ)   host: $(uname -sm)   scratch: $WORK"

[ -n "${SKIP_BUILD:-}" ] || (cd "$CLI" && CARGO_INCREMENTAL=0 cargo build --release -q -p fullrepo-server) || exit 1
$PG -d postgres -c "CREATE DATABASE $DB" && $PG -d "$DB" -c "CREATE EXTENSION IF NOT EXISTS pg_trgm"
IDP_PORT="$(free_port)"; python3 "$E2E/fake_idp.py" "$IDP_PORT" o1@example.com >/dev/null 2>&1 & IDP_PID=$!
for _ in $(seq 1 50); do curl -sf -o /dev/null "http://127.0.0.1:$IDP_PORT/realms/iso/protocol/openid-connect/certs" && break; sleep 0.1; done
PORT="$(free_port)"; URL="http://localhost:$PORT"; KEY="$(openssl rand -base64 32)"

start_server() { # extra env assignments...
  env FULLREPO_PORT="$PORT" FULLREPO_DATABASE_URL="postgres://fullrepo_user@localhost:55432/$DB" \
    FULLREPO_BLOB_PATH="$WORK/blobs" FULLREPO_AUTH_ISSUER="http://127.0.0.1:$IDP_PORT/realms/iso" \
    FULLREPO_PUBLIC_BASE_URL="$URL" FULLREPO_AUTH_COOKIE_SECURE=false FULLREPO_RUNNERS_ENABLED=true \
    FULLREPO_RUNNERS_SIGNING_KEY="$KEY" FULLREPO_RUNNERS_NATIVE_ENABLED=true "$@" \
    "$SRV" >>"$WORK/server.log" 2>&1 & SERVER_PID=$!
  for _ in $(seq 1 120); do
    [ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/auth/self" || true)" = 401 ] && return 0
    kill -0 "$SERVER_PID" 2>/dev/null || { echo "server exited"; tail -20 "$WORK/server.log"; exit 1; }; sleep 0.5
  done
}
stop_server() { kill "$1" "$SERVER_PID" 2>/dev/null; wait "$SERVER_PID" 2>/dev/null; SERVER_PID=""; }
# mcp TOKEN tool json -> raw JSON-RPC result ; ok-result structuredContent via sc
mcp() { curl -s -X POST "$URL/mcp" -H "Authorization: Bearer $1" -H 'Content-Type: application/json' \
  -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$2\",\"arguments\":$3}}"; }
sc() { jq -c 'if .result.isError then {isError:true,text:.result.content[0].text} else .result.structuredContent end'; }
M() { mcp "$AI" "$1" "$2" | sc; }      # main token
steps() { # n cmd-template (uses %i) -> JSON array
  python3 - "$@" <<'PY'
import json,sys; n=int(sys.argv[1]); t=sys.argv[2]
print(json.dumps([{"name":f"s{i}","command":t.replace("%i",str(i))} for i in range(1,n+1)]))
PY
}
batch_wait() { # id [max polls] -> final get_batch
  local b; for _ in $(seq 1 ${2:-30}); do b="$(M get_batch "{\"repo\":\"app\",\"batchId\":\"$1\",\"waitSeconds\":5}")"
    [ "$(jq -r .status <<<"$b")" != running ] && { echo "$b"; return; }; done; echo "$b"; }
stepsum() { jq -c '[.steps[]|{n:.name,s:.status,x:.exitCode}]' <<<"$1"; }

log "server, identity, repository, PAT, agent"
start_server FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE=1000
JWT="$(curl -sf "http://127.0.0.1:$IDP_PORT/mint" | jq -r .access_token)"
curl -sf -X POST "$URL/api/repositories" -H "Authorization: Bearer $JWT" -H 'Content-Type: application/json' \
  -d '{"name":"app","privateRepo":true,"defaultBranch":"main"}' >/dev/null || { echo "create repo failed"; exit 1; }
mkpat() { curl -s -X POST "$URL/api/auth/tokens" -H "Authorization: Bearer $JWT" -H 'Content-Type: application/json' \
  -d "{\"tokenName\":\"$1\",\"kind\":\"ai\"}"; }
T1="$(mkpat o1-acc-main)"; AI="$(jq -r .rawToken <<<"$T1")"; AIID="$(jq -r '.id // .tokenId // .token.id' <<<"$T1")"
[ -n "$AI" ] && [ "$AI" != null ] || { echo "no PAT: $T1"; exit 1; }
PROJECT="$WORK/projects/app"; mkdir -p "$PROJECT"
"$FR" agent setup --server "$URL" --repository app --name o1-device --no-browser >"$WORK/setup.out" 2>&1 || { cat "$WORK/setup.out"; exit 1; }
"$FR" agent share "$PROJECT" --repository app --allow-pty >/dev/null && "$FR" agent start >/dev/null
for _ in $(seq 1 50); do D="$(M list_runners '{"repo":"app"}')"; [ "$(jq -r '.runners[0].status' <<<"$D")" = online ] && break; sleep 0.2; done
DEVICE="$(jq -r '.runners[0].id' <<<"$D")"
newws() { local w; w="$(M create_workspace "{\"repo\":\"app\",\"runnerId\":\"$DEVICE\",\"project\":\"app\"}" | jq -r .id)"
  for _ in $(seq 1 25); do st="$(M get_workspace "{\"repo\":\"app\",\"workspaceId\":\"$w\"}" | jq -r '.status // "x"')"; [ "$st" = ready ] && break; sleep 0.2; done; echo "$w"; }
WS="$(newws)"; echo "device $DEVICE workspace $WS ($(jq -c '{kind:.runners[0].kind,status:.runners[0].status}' <<<"$D"))"
RB() { local x="${2:-}"; [[ "$x" == *idempotencyKey* ]] || x="$x,\"idempotencyKey\":\"k-$RANDOM$RANDOM$RANDOM\""
  M run_batch "{\"repo\":\"app\",\"workspaceId\":\"${3:-$WS}\",\"steps\":$1$x}"; }   # steps-json [,extra fields]

log "1. ten sequential commands in one batch"
S="$(steps 10 'echo step-%i; echo %i >> order.txt; exit 0')"
B="$(RB "$S" ',"idempotencyKey":"acc-1"')"; ID1="$(jq -r .id <<<"$B")"; B="$(batch_wait "$ID1")"
ord="$(tr '\n' ' ' <"$PROJECT/order.txt")"
[ "$(jq -r .status <<<"$B")" = completed ] && [ "$(jq '[.steps[]|select(.status=="completed" and .exitCode==0)]|length' <<<"$B")" = 10 ] && [ "$ord" = "1 2 3 4 5 6 7 8 9 10 " ] \
  && check PASS "1 ten sequential steps" "run_batch+get_batch: status completed; $(stepsum "$B"); file order: $ord" \
  || check FAIL "1 ten sequential steps" "$B | order: $ord"

log "2. bounded waiting"
FAST="$(M start_execution "{\"repo\":\"app\",\"workspaceId\":\"$WS\",\"command\":\"echo quick\",\"waitSeconds\":10}")"
t0=$(date +%s); SLOW="$(M start_execution "{\"repo\":\"app\",\"workspaceId\":\"$WS\",\"command\":\"sleep 8; echo slow\",\"waitSeconds\":2}")"; dt=$(( $(date +%s)-t0 ))
SLOWID="$(jq -r .id <<<"$SLOW")"
[ "$(jq -r .status <<<"$FAST")" = completed ] && [ "$(jq -r .status <<<"$SLOW")" = running ] && [ $dt -le 4 ] \
  && check PASS "2 waitSeconds bounded" "fast: $(jq -c '{status,exitCode,logTail}' <<<"$FAST"); slow returned after ${dt}s: $(jq -c '{id,status}' <<<"$SLOW")" \
  || check FAIL "2 waitSeconds bounded" "fast=$FAST slow=$SLOW dt=$dt"
for _ in $(seq 1 6); do st="$(M get_execution "{\"repo\":\"app\",\"executionId\":\"$SLOWID\",\"waitSeconds\":5}" | jq -r ".status // \"x\"")"; [ "$st" != running ] && break; done; echo "  slow execution ended: $st"

log "3. step history and full output"
S="$(steps 2 'for i in $(seq 1 300); do echo line-$i-%i; done')"
B="$(batch_wait "$(jq -r .id <<<"$(RB "$S")")")"; EX="$(jq -r '.steps[1].executionId' <<<"$B")"
E="$(M get_execution "{\"repo\":\"app\",\"executionId\":\"$EX\"}")"
L="$(M get_execution_logs "{\"repo\":\"app\",\"executionId\":\"$EX\"}")"
nl="$(jq -r '[.entries[]?.text // .entries[]?.data // empty]|join("")' <<<"$L" | grep -c '^line-')"
[ "$(jq -r .batchId <<<"$E")" = "$(jq -r .id <<<"$B")" ] && [ "$(jq -r .batchStep <<<"$E")" != null ] && [ "$nl" = 300 ] \
  && check PASS "3 execution history + full logs of a step" "get_execution: $(jq -c '{status,exitCode,batchId,batchStep,durationMs}' <<<"$E"); get_execution_logs returned $nl/300 lines; logTail $(jq -r '.logTail|length' <<<"$E") chars" \
  || check FAIL "3 execution history + full logs" "E=$(jq -c 'del(.logTail)' <<<"$E") lines=$nl L=$(cut -c1-300 <<<"$L")"

log "4. cancel a running batch"
S="$(steps 5 'echo %i >> cancel.txt; sleep 30')"
ID="$(jq -r .id <<<"$(RB "$S")")"; sleep 3
C="$(M cancel_execution "{\"repo\":\"app\",\"batchId\":\"$ID\"}")"; B="$(batch_wait "$ID" 6)"
cn="$(wc -l <"$PROJECT/cancel.txt" | tr -d ' ')"
[ "$(jq -r .status <<<"$B")" = cancelled ] && [ "$cn" = 1 ] \
  && check PASS "4 batch cancellation" "cancel: $(cut -c1-120 <<<"$C"); batch $(jq -r .status <<<"$B") $(stepsum "$B"); steps that ran: $cn" \
  || check FAIL "4 batch cancellation" "$(stepsum "$B") status=$(jq -r .status <<<"$B") ran=$cn cancel=$C"

log "5. stop-on-error and continueOnError"
S='[{"name":"a","command":"echo a"},{"name":"b","command":"exit 3"},{"name":"c","command":"echo c"}]'
B1="$(batch_wait "$(jq -r .id <<<"$(RB "$S")")")"
S2='[{"name":"a","command":"echo a"},{"name":"b","command":"exit 3","continueOnError":true},{"name":"c","command":"echo c"}]'
B2="$(batch_wait "$(jq -r .id <<<"$(RB "$S2")")")"
[ "$(jq -r .status <<<"$B1")" = failed ] && [ "$(jq -r '.steps[2].status' <<<"$B1")" = skipped ] && [ "$(jq -r '.steps[1].exitCode' <<<"$B1")" = 3 ] && [ "$(jq -r '.steps[2].status' <<<"$B2")" = completed ] \
  && check PASS "5 stop-on-error / continueOnError" "default: $(jq -r .status <<<"$B1") $(stepsum "$B1"); continueOnError: $(jq -r .status <<<"$B2") $(stepsum "$B2")" \
  || check FAIL "5 stop-on-error / continueOnError" "$(stepsum "$B1") // $(stepsum "$B2") status2=$(jq -r .status <<<"$B2")"

log "6. idempotent replay"
S="$(steps 3 'echo %i >> idem.txt')"
R1="$(RB "$S" ',"idempotencyKey":"acc-6"')"; batch_wait "$(jq -r .id <<<"$R1")" >/dev/null
R2="$(RB "$S" ',"idempotencyKey":"acc-6"')"; sleep 1
n="$(wc -l <"$PROJECT/idem.txt" | tr -d ' ')"
dbn="$($PG -d "$DB" -c "select count(*) from fullrepo_executions e join fullrepo_execution_batches b on b.id=e.batch_id where b.id='$(jq -r .id <<<"$R1")'" 2>&1)"
[ "$(jq -r .id <<<"$R1")" = "$(jq -r .id <<<"$R2")" ] && [ "$n" = 3 ] \
  && check PASS "6 idempotent replay" "same id $(jq -r .id <<<"$R1") (replay status $(jq -r .status <<<"$R2")); command ran $n times for 3 steps; executions rows in DB: $dbn" \
  || check FAIL "6 idempotent replay" "R1=$(jq -c '{id,status}' <<<"$R1") R2=$R2 runs=$n db=$dbn"

log "10a. revoke the PAT mid-batch"
T2="$(mkpat o1-acc-revoke)"; AI2="$(jq -r .rawToken <<<"$T2")"; AI2ID="$(jq -r '.id // .tokenId // .token.id' <<<"$T2")"
S='[{"name":"r1","command":"sleep 4; echo r1"},{"name":"r2","command":"echo r2 >> revoked.txt"},{"name":"r3","command":"echo r3 >> revoked.txt"}]'
ID="$(mcp "$AI2" run_batch "{\"repo\":\"app\",\"workspaceId\":\"$WS\",\"steps\":$S,\"idempotencyKey\":\"k-rev\"}" | sc | jq -r .id)"; sleep 1.5
rc="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE "$URL/api/auth/tokens/$AI2ID" -H "Authorization: Bearer $JWT")"
B="$(batch_wait "$ID" 6)"
[ "$(jq -r .status <<<"$B")" = failed ] && [ ! -s "$PROJECT/revoked.txt" ] \
  && check PASS "10a PAT revoked mid-batch" "DELETE token -> HTTP $rc; batch $(jq -r .status <<<"$B") endReason=$(jq -r .endReason <<<"$B") error=$(jq -r .error <<<"$B" | cut -c1-80); $(stepsum "$B"); later steps ran: no" \
  || check FAIL "10a PAT revoked mid-batch" "rc=$rc $(jq -c '{status,endReason,error}' <<<"$B") $(stepsum "$B") file=$(cat "$PROJECT/revoked.txt" 2>&1)"

log "8. agent disconnect / reconnect during a batch"
S='[{"name":"d1","command":"echo d1 >> disc.txt"},{"name":"d2","command":"sleep 8; echo d2 >> disc.txt"},{"name":"d3","command":"echo d3 >> disc.txt"}]'
ID="$(jq -r .id <<<"$(RB "$S")")"; sleep 3
"$FR" agent stop >/dev/null; sleep 2; "$FR" agent start >/dev/null
B="$(batch_wait "$ID" 8)"
echo "  disc.txt: $(tr '\n' ' ' <"$PROJECT/disc.txt")"
RUN8="$(jq -r .status <<<"$B")"; d3="$(grep -c d3 "$PROJECT/disc.txt")"
[ "$RUN8" != running ] && [ "$d3" = 0 ] \
  && check PASS "8 agent stop/start mid-batch (documented: interrupted step ends the batch, never re-run)" "batch $RUN8 $(stepsum "$B"); error=$(jq -r .error <<<"$B"|cut -c1-100); d3 ran: $d3" \
  || check FAIL "8 agent stop/start mid-batch" "status=$RUN8 $(stepsum "$B") disc=$(tr '\n' ' ' <"$PROJECT/disc.txt")"
for _ in $(seq 1 50); do [ "$(M list_runners '{"repo":"app"}' | jq -r '.runners[0].status')" = online ] && break; sleep 0.2; done

log "7. server killed (kill -9) while a step runs, then restarted"
S='[{"name":"k1","command":"echo k1 >> kill.txt"},{"name":"k2","command":"sleep 8; echo k2 >> kill.txt"},{"name":"k3","command":"echo k3 >> kill.txt"},{"name":"k4","command":"echo k4 >> kill.txt"}]'
ID="$(jq -r .id <<<"$(RB "$S")")"; sleep 3
stop_server -KILL; sleep 1; start_server FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE=1000
for _ in $(seq 1 40); do M get_batch "{\"repo\":\"app\",\"batchId\":\"$ID\"}" >/dev/null 2>&1 && break; sleep 0.5; done
B="$(batch_wait "$ID" 8)"; sleep 1
k="$(tr '\n' ' ' <"$PROJECT/kill.txt")"
dups="$($PG -d "$DB" -c "select count(*) from (select batch_step from fullrepo_executions where batch_id='$ID' group by 1 having count(*)>1) x")"
echo "  kill.txt: $k ; duplicate step rows: $dups"
c1="$(grep -c k1 "$PROJECT/kill.txt")"; c2="$(grep -c k2 "$PROJECT/kill.txt")"
[ "$(jq -r .status <<<"$B")" != running ] && [ "$c1" = 1 ] && [ "$c2" -le 1 ] && [ "$dups" = 0 ] && [ "$(jq -r '.steps[0].status' <<<"$B")" = completed ] \
  && check PASS "7 server kill -9 mid-batch" "batch $(jq -r .status <<<"$B") $(stepsum "$B"); error=$(jq -r .error <<<"$B"|cut -c1-100); marker lines: $k; duplicate step rows $dups" \
  || check FAIL "7 server kill -9 mid-batch" "status=$(jq -r .status <<<"$B") $(stepsum "$B") file=$k dups=$dups"

log "9. execution rate limit (MAX_EXECUTIONS_PER_MINUTE=6)"
stop_server -TERM; echo "  waiting 65 s so earlier executions leave the one-minute window"; sleep 65
start_server FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE=6
for _ in $(seq 1 50); do [ "$(M list_runners '{"repo":"app"}' | jq -r '.runners[0].status')" = online ] && break; sleep 0.5; done
S="$(steps 9 'echo r%i >> rate.txt')"
ID="$(jq -r .id <<<"$(RB "$S")")"; sleep 20
B="$(M get_batch "{\"repo\":\"app\",\"batchId\":\"$ID\"}")"; ran="$(wc -l <"$PROJECT/rate.txt" | tr -d ' ')"
echo "  after 20 s: $(jq -r .status <<<"$B") $(stepsum "$B"); ran $ran"
B="$(batch_wait "$ID" 20)"; ran2="$(wc -l <"$PROJECT/rate.txt" | tr -d ' ')"
SE="$(M start_execution "{\"repo\":\"app\",\"workspaceId\":\"$WS\",\"command\":\"echo x\"}")"
[ "$ran" -le 6 ] && check PASS "9 rate limit counts batch steps" "limit 6/min, 9-step batch: only $ran steps ran in the first 20 s; final $(jq -r .status <<<"$B") endReason=$(jq -r .endReason <<<"$B") $(stepsum "$B") (ran $ran2); then start_execution: $(cut -c1-140 <<<"$SE")" \
  || check FAIL "9 rate limit counts batch steps" "ran=$ran status=$(jq -r .status <<<"$B")"

log "10b. batch lifetime 5 s"
stop_server -TERM; start_server FULLREPO_RUNNERS_MAX_EXECUTIONS_PER_MINUTE=1000 FULLREPO_RUNNERS_BATCH_MAX_LIFETIME_SECONDS=5
for _ in $(seq 1 50); do [ "$(M list_runners '{"repo":"app"}' | jq -r '.runners[0].status')" = online ] && break; sleep 0.5; done
S='[{"name":"l1","command":"sleep 7"},{"name":"l2","command":"echo l2 >> life.txt"}]'
ID="$(jq -r .id <<<"$(RB "$S")")"; B="$(batch_wait "$ID" 6)"
[ "$(jq -r .endReason <<<"$B")" = batch_expired ] && [ ! -s "$PROJECT/life.txt" ] \
  && check PASS "10b lifetime 5 s -> batch_expired" "status $(jq -r .status <<<"$B") endReason=batch_expired error=$(jq -r .error <<<"$B"|cut -c1-90); $(stepsum "$B"); step 2 ran: no" \
  || check FAIL "10b lifetime 5 s -> batch_expired" "$(jq -c '{status,endReason,error}' <<<"$B") $(stepsum "$B")"

log "sandbox"
if docker images | grep -qi 'fullrepo.*sandbox'; then echo "  sandbox images present: not exercised by this script"; else check SKIP "sandbox batch" "no local FullRepo sandbox images (docker images); not built"; fi

log "SUMMARY"; printf '%s\n' "${RESULTS[@]}" | tr '|' '\t'
echo "(Bearer-JWT exp and web-session expiry: covered by integration tests, not repeated here.)"
