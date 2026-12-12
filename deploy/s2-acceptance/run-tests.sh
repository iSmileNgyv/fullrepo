#!/usr/bin/env bash
# Runs the built test binaries on the host (see build.sh). Results: /var/tmp/$RID/results/*.log
#   RID=... ./run-tests.sh cli|containers|acceptance|contract
set -uo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"; SRC="$ROOT/src"; OUT="$ROOT/results"; mkdir -p "$OUT"
EA=$(cat "$ROOT/engine-a"); EB=$(cat "$ROOT/engine-b")
export FULLREPO_TEST_PG_CONTAINER="$RID-pg"
# What `cargo test` would set for the CLI's integration tests.
export CARGO_BIN_EXE_fullrepo="$SRC/cli/target/debug/fullrepo" CARGO_BIN_EXE_fr="$SRC/cli/target/debug/fr"
run_list() { # list filter extra-args...
  local list="$1" filter="$2"; shift 2
  while IFS=$'\t' read -r exe dir name kind; do
    [[ -n "$filter" && "$name" != "$filter" ]] && continue
    echo "== $name ($kind)"
    (cd "$dir" && "$exe" "$@") > "$OUT/$name-$kind.log" 2>&1
    echo "exit=$? $(grep -E '^test result' "$OUT/$name-$kind.log" | tail -1)"
  done < "$list"
}
case "${1:?}" in
  cli)        run_list "$SRC/tests-cli.txt" "${2:-}" --test-threads=4 ;;
  containers) DOCKER_HOST="$EA" FULLREPO_TEST_ENGINE="$EA" FULLREPO_TEST_ENGINE_B="$EB" \
                run_list "$SRC/tests-cli.txt" workspaces --ignored --test-threads=1 --nocapture --skip linux_acceptance ;;
  acceptance) for side in a b; do S=${side^^}
                export FULLREPO_TEST_OS_USER_$S="$(cat "$ROOT/user-$side")" FULLREPO_TEST_OS_HOME_$S="$ROOT/home/$side" \
                       FULLREPO_TEST_OS_ENGINE_$S="$(cat "$ROOT/engine-$side")"; done
              run_list "$SRC/tests-cli.txt" workspaces --ignored --exact linux_acceptance_with_runner_processes_of_two_os_users --nocapture ;;
  contract)   # Ports chosen by the kernel and checked again: a fixed port may belong to another service.
              free() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
              PORT=$(free); IDP=$(free)
              for p in $PORT $IDP; do ss -ltnH "sport = :$p" | grep -q . && { echo "port $p busy"; exit 1; }; done
              TMP="$ROOT/contract"; rm -rf "$TMP"; mkdir -p "$TMP/blobs"; OUT="$ROOT/results/contract"; mkdir -p "$OUT"
              docker exec "$RID-pg" dropdb -U fullrepo_user --if-exists fullrepo_contract
              docker exec "$RID-pg" createdb -U fullrepo_user fullrepo_contract
              (cd "$SRC/contract-tests/fixtures/idp" && exec python3 -m http.server $IDP --bind 127.0.0.1 > "$TMP/idp.log" 2>&1) & IDP_PID=$!
              FULLREPO_DATABASE_URL="postgres://fullrepo_user@127.0.0.1:55432/fullrepo_contract" FULLREPO_PORT=$PORT \
              FULLREPO_AUTH_ISSUER="http://127.0.0.1:$IDP/realms/iso" FULLREPO_PUBLIC_BASE_URL="http://127.0.0.1:$PORT" \
              FULLREPO_AUTH_COOKIE_SECURE=false FULLREPO_BLOB_PATH="$TMP/blobs" \
                "$SRC/cli/target/release/fullrepo-server" > "$TMP/server.log" 2>&1 & SERVER_PID=$!
              for _ in $(seq 1 120); do curl -s -o /dev/null "http://127.0.0.1:$PORT/healthz" && break; sleep 0.5; done
              kill -0 $SERVER_PID && kill -0 $IDP_PID || { echo "server or IdP did not start"; tail -5 "$TMP"/*.log; exit 1; }
              [[ "$(curl -s "http://127.0.0.1:$IDP/realms/iso/protocol/openid-connect/certs" | head -c 1)" == "{" ]] || { echo "IdP check failed"; exit 1; }
              FULLREPO_BASE_URL="http://127.0.0.1:$PORT" FULLREPO_TEST_ISSUER="http://127.0.0.1:$IDP/realms/iso" FULLREPO_BLOB_DIR="$TMP/blobs" \
                run_list "$SRC/tests-contract.txt" "" --test-threads=4
              kill $SERVER_PID $IDP_PID
              docker exec "$RID-pg" psql -U fullrepo_user -d fullrepo_contract -Atc \
                "select max(version) from _sqlx_migrations; select count(*) from pg_tables where tablename like 'fullrepo_runner%' or tablename in ('fullrepo_workspaces','fullrepo_executions')" ;;
esac
