#!/usr/bin/env bash
# S3.1 native acceptance on a shared Linux host (run as root there). Creates ONLY resources named
# after $RID: the PostgreSQL test container $RID-pg (--network none), the system user of the tests,
# files under /var/tmp/$RID. Every test process runs inside that container's network namespace (only
# a loopback interface) in a systemd scope with limits: nothing can reach another service of the host.
# The binaries were built beforehand in rust:1-bookworm (src/build.log).
#   RID=frs31-YYYYMMDD-xxxx ./run-linux.sh setup|native|e2e|teardown
set -euo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"; SRC="$ROOT/src"
U="${RID//-/}t"; U="${U:0:31}"
pg_pid() { docker inspect -f '{{.State.Pid}}' "$RID-pg"; }
isolated() { # unit-name command...: in the namespace of $RID-pg, with limits
  local unit="$1"; shift
  [[ "$(docker inspect -f '{{.HostConfig.NetworkMode}}' "$RID-pg")" == none ]] || { echo "$RID-pg is not --network none"; exit 1; }
  systemd-run --quiet --scope --collect --unit="$RID-$unit" -p MemoryMax=6G -p CPUQuota=300% -p TasksMax=2048 \
    nsenter --net="/proc/$(pg_pid)/ns/net" -- "$@"
}

case "${1:?mode}" in
  setup)
    docker run -d --name "$RID-pg" --label "fullrepo.s31-acceptance=$RID" --network none --memory=1g \
      --tmpfs /var/lib/postgresql/data:size=1g -e POSTGRES_HOST_AUTH_METHOD=trust \
      -e POSTGRES_USER=fullrepo_user -e POSTGRES_DB=fullrepo_rs_test postgres:17-alpine postgres -c port=55432 >/dev/null
    for _ in $(seq 1 60); do docker exec "$RID-pg" pg_isready -q -p 55432 -U fullrepo_user && break; sleep 1; done
    useradd --system --create-home --home-dir "$ROOT/home" --shell /usr/sbin/nologin "$U"
    install -d -o "$U" -m 0700 "$ROOT/tmp"
    install -d -m 0700 "$ROOT/tmp-e2e"
    chmod -R a+rX "$SRC"
    printf '#!/bin/sh\nexec docker exec -i %s psql "$@"\n' "$RID-pg" > "$ROOT/psql.sh"; chmod 0755 "$ROOT/psql.sh"
    echo "setup: $RID-pg, user $U"
    ;;
  native)
    bin="$(grep -o 'target/debug/[^ )]*/native-[0-9a-f]*' "$SRC/native-build.txt" | head -1)"
    { echo "commit: $(cat "$ROOT/commit")"; echo "host: $(. /etc/os-release; echo "$PRETTY_NAME") $(uname -r) $(uname -m); $(grep -m1 rustc "$SRC/build.log")"
      echo "user: $U (unprivileged); network namespace of $RID-pg: $(nsenter --net="/proc/$(pg_pid)/ns/net" ip -o link | awk -F': ' '{print $2}' | tr '\n' ' ')"
      echo "date: $(date -u +%FT%TZ)"; echo
    } > "$ROOT/01-native-linux.txt"
    cd "$SRC/cli"
    isolated native setpriv --reuid="$U" --regid="$U" --init-groups --reset-env -- \
      env HOME="$ROOT/home" TMPDIR="$ROOT/tmp" PATH=/usr/local/bin:/usr/bin:/bin "$SRC/cli/$bin" >> "$ROOT/01-native-linux.txt" 2>&1
    ;;
  e2e)
    # root: the script reaches the test database through `docker exec`. Its commands touch only its
    # temporary directory; without a user bus, `autostart` writes the unit file and nothing else.
    { echo "commit: $(cat "$ROOT/commit"); as root in the network namespace of $RID-pg, HOME and TMPDIR under $ROOT/tmp-e2e"; echo; } > "$ROOT/02-agent-e2e-linux.txt"
    cd "$SRC/cli"
    isolated e2e env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS SKIP_BUILD=1 TMPDIR="$ROOT/tmp-e2e" \
      FULLREPO_TEST_PG_CONTAINER="$RID-pg" PSQL="$ROOT/psql.sh" bash e2e/agent.sh >> "$ROOT/02-agent-e2e-linux.txt" 2>&1
    ;;
  teardown)
    # Only what setup created.
    pkill -KILL -u "$U" 2>/dev/null || true
    docker rm -f "$RID-pg" >/dev/null 2>&1 || true
    userdel "$U" 2>/dev/null || true
    echo "teardown: $RID-pg and $U removed; $ROOT kept until its evidence is copied"
    ;;
esac
