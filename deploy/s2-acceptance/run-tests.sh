#!/usr/bin/env bash
# Runs the built test binaries (build.sh) on the host, inside the network namespace of the test
# PostgreSQL container, which has only a loopback interface (setup.sh), and in a systemd scope with
# memory, CPU and process limits. Tests can reach PostgreSQL and the processes of their own run;
# nothing else on the host or beyond, so no request can land on another service, whatever port it
# uses. Every invocation writes to a new directory under results/; nothing is overwritten.
#
#   RID=... ./run-tests.sh MODE [ARGS]
#     cli [BINARY]            all non-ignored tests (or one test binary), 4 threads
#     repeat N BINARY [ARGS]  one test binary N times, one log per run (ARGS go to the binary)
#     containers              container tests on the rootless engine(s), except the OS-user tests
#                             (containers, acceptance, https: TIMES=n repeats them, one log each)
#     acceptance              runner processes of two OS users
#     https                   runner over HTTPS: certificate validation and rejection
#     network                 S3: dependencies only from allowed registries (runner process of OS user A
#                             in the host's network namespace, reaching the test server through a Unix
#                             socket; needs ../s3-acceptance/images.sh and internet access)
#     contract                REST contract suite against the release server
#     rollback                previous release on a database prepared by this one (src-prev)
set -uo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"; SRC="$ROOT/src"
mode="${1:?mode}"

if [[ "${FR_IN_NETNS:-}" != 1 ]]; then
  [[ "$(docker inspect -f '{{.HostConfig.NetworkMode}}' "$RID-pg")" == none ]] \
    || { echo "$RID-pg must run with --network none"; exit 1; }
  pid=$(docker inspect -f '{{.State.Pid}}' "$RID-pg")
  mkdir -p "$ROOT/results"
  n=$(( $(find "$ROOT/results" -mindepth 1 -maxdepth 1 -type d | wc -l) + 1 ))
  OUT="$ROOT/results/$(printf %03d "$n")-$mode-$(date -u +%Y%m%dT%H%M%SZ)"
  mkdir "$OUT" || exit 1
  echo "results: $OUT"
  # Evidence for the check inside: the host's address and a port in use on the host's loopback.
  HOST_IP=$(ip route get 1.1.1.1 | awk '{for (i = 1; i < NF; i++) if ($i == "src") print $(i+1)}')
  HOST_LO=$(ss -ltnH 'src 127.0.0.1' | awk '{print $4}' | head -1)
  exec systemd-run --quiet --scope --collect --unit="$RID-tests-$n" \
    -p MemoryMax=10G -p CPUQuota=600% -p TasksMax=8192 \
    nsenter --net="/proc/$pid/ns/net" -- env FR_IN_NETNS=1 OUT="$OUT" RID="$RID" TIMES="${TIMES:-1}" HOST_IP="$HOST_IP" HOST_LO="$HOST_LO" bash "$0" "$@"
fi

# ---- inside the namespace
{
  echo "date: $(date -u +%FT%TZ)"
  echo "interfaces: $(ip -o link | awk -F': ' '{print $2}' | tr '\n' ' ')"
  # A port of another service on the host's loopback (here it would be our own, empty loopback).
  echo "host loopback port in use outside: $HOST_LO"
  for target in 1.1.1.1:443 8.8.8.8:53 "$HOST_IP:22" "$HOST_LO"; do
    [[ "$target" == :* || "$target" == *: || "$target" != *:* ]] && continue
    if timeout 3 bash -c "echo > /dev/tcp/${target%:*}/${target##*:}" 2>/dev/null; then
      echo "REACHABLE $target"
    else
      echo "unreachable $target"
    fi
  done
} > "$OUT/isolation.txt"
if [[ "$(ip -o link | awk -F': ' '{print $2}')" != lo ]] || grep -q REACHABLE "$OUT/isolation.txt"; then
  echo "not isolated:"; cat "$OUT/isolation.txt"; exit 1
fi

EA=$(cat "$ROOT/engine-a"); EB=$(cat "$ROOT/engine-b")
export FULLREPO_TEST_PG_CONTAINER="$RID-pg"
# What `cargo test` would set for the CLI's integration tests.
export CARGO_BIN_EXE_fullrepo="$SRC/cli/target/debug/fullrepo" CARGO_BIN_EXE_fr="$SRC/cli/target/debug/fr"
os_users() {
  for side in a b; do S=${side^^}
    export FULLREPO_TEST_OS_USER_$S="$(cat "$ROOT/user-$side")" FULLREPO_TEST_OS_HOME_$S="$ROOT/home/$side" \
           FULLREPO_TEST_OS_ENGINE_$S="$(cat "$ROOT/engine-$side")"
  done
}
run_list() { # list filter log-suffix extra-args...
  local list="$1" filter="$2" suffix="$3"; shift 3
  while IFS=$'\t' read -r exe dir name kind; do
    [[ -n "$filter" && "$name" != "$filter" ]] && continue
    local log="$OUT/$name-$kind$suffix.log"
    (cd "$dir" && "$exe" "$@") > "$log" 2>&1
    echo "== $name ($kind)$suffix exit=$? $(grep -E '^test result' "$log" | tail -1)"
  done < "$list"
}

start_server() { # binary database port idp-port extra-env... ; prints the PID
  local binary="$1" db="$2" port="$3" idp="$4"; shift 4
  env FULLREPO_DATABASE_URL="postgres://fullrepo_user@127.0.0.1:55432/$db" FULLREPO_PORT="$port" \
      FULLREPO_AUTH_ISSUER="http://127.0.0.1:$idp/realms/iso" FULLREPO_PUBLIC_BASE_URL="http://127.0.0.1:$port" \
      FULLREPO_AUTH_COOKIE_SECURE=false FULLREPO_BLOB_PATH="$TMP/blobs" "$@" \
      "$binary" >> "$OUT/server-$db.log" 2>&1 &
  local server=$!
  for _ in $(seq 1 120); do curl -s -o /dev/null "http://127.0.0.1:$port/healthz" && break; sleep 0.5; done
  kill -0 "$server" 2>/dev/null || { echo "server $binary did not start" >&2; tail -5 "$OUT/server-$db.log" >&2; return 1; }
  echo "$server"
}
stop() { kill "$1"; for _ in $(seq 1 50); do kill -0 "$1" 2>/dev/null || return 0; sleep 0.2; done; kill -9 "$1"; }
fresh_db() { docker exec "$RID-pg" dropdb -p 55432 -U fullrepo_user --if-exists "$1"; docker exec "$RID-pg" createdb -p 55432 -U fullrepo_user "$1"; }
sql() { docker exec "$RID-pg" psql -p 55432 -U fullrepo_user -d "$1" -Atc "$2"; }
RUNNER_TABLES="select count(*) from pg_tables where tablename like 'fullrepo_runner%' or tablename in ('fullrepo_workspaces','fullrepo_executions','fullrepo_execution_logs')"
contract() { # base-url issuer
  FULLREPO_BASE_URL="$1" FULLREPO_TEST_ISSUER="$2" FULLREPO_BLOB_DIR="$TMP/blobs" \
    run_list "$SRC/tests-contract.txt" "" "${3:-}" --test-threads=4
}
idp() { (cd "$SRC/contract-tests/fixtures/idp" && exec python3 -m http.server "$1" --bind 127.0.0.1 > "$OUT/idp.log" 2>&1) & echo $!; }

case "$mode" in
  cli)        run_list "$SRC/tests-cli.txt" "${2:-}" "" --test-threads=4 ;;
  repeat)     count="${2:?count}"; binary="${3:?binary}"; shift 3
              for i in $(seq 1 "$count"); do run_list "$SRC/tests-cli.txt" "$binary" "-$i" "$@"; done ;;
  containers) for i in $(seq 1 "${TIMES:-1}"); do
                DOCKER_HOST="$EA" FULLREPO_TEST_ENGINE="$EA" FULLREPO_TEST_ENGINE_B="$EB" \
                  run_list "$SRC/tests-cli.txt" workspaces "-containers-$i" --ignored --test-threads=1 --nocapture \
                  --skip linux_acceptance --skip runner_over_https --skip dependencies_come_only_from_allowed_registries
              done ;;
  acceptance) os_users
              for i in $(seq 1 "${TIMES:-1}"); do
                run_list "$SRC/tests-cli.txt" workspaces "-acceptance-$i" --ignored --exact linux_acceptance_with_runner_processes_of_two_os_users --nocapture
              done ;;
  https)      os_users
              for i in $(seq 1 "${TIMES:-1}"); do
                run_list "$SRC/tests-cli.txt" workspaces "-https-$i" --ignored --exact runner_over_https_checks_certificates --nocapture
              done ;;
  network)    os_users
              for i in $(seq 1 "${TIMES:-1}"); do
                run_list "$SRC/tests-cli.txt" workspaces "-network-$i" --ignored --exact dependencies_come_only_from_allowed_registries --nocapture
              done ;;
  contract)   TMP="$OUT/tmp"; mkdir -p "$TMP/blobs"
              fresh_db fullrepo_contract
              IDP_PID=$(idp 18182)
              SERVER=$(start_server "$SRC/cli/target/release/fullrepo-server" fullrepo_contract 18181 18182) || exit 1
              [[ "$(curl -s http://127.0.0.1:18182/realms/iso/protocol/openid-connect/certs | head -c 1)" == "{" ]] || { echo "IdP check failed"; exit 1; }
              contract "http://127.0.0.1:18181" "http://127.0.0.1:18182/realms/iso"
              stop "$SERVER"; stop "$IDP_PID"
              echo "migration $(sql fullrepo_contract 'select max(version) from _sqlx_migrations'), runner tables $(sql fullrepo_contract "$RUNNER_TABLES") (runners off)" ;;
  rollback)   TMP="$OUT/tmp"; mkdir -p "$TMP/blobs"
              PREV="$ROOT/src-prev/cli/target/release/fullrepo-server"; NEW="$SRC/cli/target/release/fullrepo-server"
              [[ -x "$PREV" ]] || { echo "no previous release built"; exit 1; }
              KEYS=(FULLREPO_RUNNERS_ENABLED=true FULLREPO_RUNNERS_SIGNING_KEY=BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=)
              fresh_db fullrepo_contract
              IDP_PID=$(idp 18182)
              # 1. This release with runners on creates its tables; 2. the previous release runs on
              # that database and passes the contract suite; 3. this release starts again on it.
              SERVER=$(start_server "$NEW" fullrepo_contract 18181 18182 "${KEYS[@]}") || exit 1; stop "$SERVER"
              echo "after S2 (runners on): migration $(sql fullrepo_contract 'select max(version) from _sqlx_migrations'), runner tables $(sql fullrepo_contract "$RUNNER_TABLES")"
              SERVER=$(start_server "$PREV" fullrepo_contract 18181 18182) || exit 1
              echo "previous release started on that database"
              contract "http://127.0.0.1:18181" "http://127.0.0.1:18182/realms/iso" "-previous"
              stop "$SERVER"
              SERVER=$(start_server "$NEW" fullrepo_contract 18181 18182 "${KEYS[@]}") || exit 1
              echo "S2 started again on it: $(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:18181/healthz)"
              stop "$SERVER"; stop "$IDP_PID" ;;
  *)          echo "unknown mode $mode"; exit 1 ;;
esac
