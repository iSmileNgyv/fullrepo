#!/usr/bin/env bash
# S4 browser checks on a shared Linux host (run as root there). Creates ONLY resources named after
# $RID: containers $RID-pg (PostgreSQL, --network none), $RID-build, $RID-install, $RID-test, and files
# under /var/tmp/$RID. The browsers run in Playwright's own image (its system libraries stay out of
# the host); the test container shares the network namespace of $RID-pg (loopback only).
#   RID=frs4-YYYYMMDD-xxxx ./run-linux.sh build|setup|install|test|teardown
set -euo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"
IMAGE=mcr.microsoft.com/playwright:v1.66.0-noble
limits=(--memory=6g --cpus=3 --pids-limit=2048)

case "${1:?mode}" in
  build) # the test binary and fr, from $ROOT/src (git archive of the commit in $ROOT/commit)
    docker run --rm --name "$RID-build" "${limits[@]}" -v "$ROOT:/work" -w /work/src/cli \
      -e CARGO_HOME=/work/cargo -e CARGO_TARGET_DIR=/work/target -e CARGO_INCREMENTAL=0 rust:1-bookworm \
      sh -c 'apt-get update -qq && apt-get install -y -qq libdbus-1-dev pkg-config >/dev/null && rustc --version; cargo build -q -p fullrepo-cli && cargo test -q --no-run -p fullrepo-server --test native 2>&1' \
      > "$ROOT/build.log" 2>&1
    find "$ROOT/target/debug" -type f -name 'native-*' -perm -u+x | grep -v '\.d$' | head -1 | sed "s|^$ROOT|/work|" > "$ROOT/native-bin"
    cat "$ROOT/native-bin"
    ;;
  setup)
    docker run -d --name "$RID-pg" --label "fullrepo.s4-acceptance=$RID" --network none --memory=1g \
      --tmpfs /var/lib/postgresql/data:size=1g -e POSTGRES_HOST_AUTH_METHOD=trust \
      -e POSTGRES_USER=fullrepo_user -e POSTGRES_DB=fullrepo_rs_test postgres:17-alpine postgres -c port=55432 >/dev/null
    for _ in $(seq 1 60); do docker exec "$RID-pg" pg_isready -q -p 55432 -U fullrepo_user && break; sleep 1; done
    install -d -o 1001 -g 1001 "$ROOT/home" "$ROOT/tmp" "$ROOT/ms-playwright"
    echo "setup: $RID-pg"
    ;;
  install) # fr agent browser install, as a device owner would run it (network for npm and downloads)
    docker run --rm --name "$RID-install" "${limits[@]}" --user 1001:1001 -v "$ROOT:/work" \
      -e HOME=/work/home -e FULLREPO_AGENT_HOME=/work/home/.fullrepo-agent -e PLAYWRIGHT_BROWSERS_PATH=/work/ms-playwright \
      "$IMAGE" sh -c '/work/target/debug/fr agent browser install --engine chromium --engine firefox --engine webkit 2>&1 | grep -v "|" ; /work/target/debug/fr agent browser status' \
      > "$ROOT/evidence/01-install-linux.txt" 2>&1
    cat "$ROOT/evidence/01-install-linux.txt"
    ;;
  test)
    { echo "commit: $(cat "$ROOT/commit")"; echo "host: $(. /etc/os-release; echo "$PRETTY_NAME") $(uname -r) $(uname -m)";
      echo "image: $IMAGE ($(docker image inspect -f '{{.Id}}' "$IMAGE"))"; echo "user: pwuser (1001), network namespace of $RID-pg"; echo "date: $(date -u +%FT%TZ)"; echo; } > "$ROOT/evidence/02-browser-linux.txt"
    [[ "$(docker inspect -f '{{.HostConfig.NetworkMode}}' "$RID-pg")" == none ]]
    docker run --rm --name "$RID-test" "${limits[@]}" --user 1001:1001 --network "container:$RID-pg" -v "$ROOT:/work" \
      -e HOME=/work/home -e TMPDIR=/work/tmp -e PLAYWRIGHT_BROWSERS_PATH=/work/ms-playwright \
      -e FULLREPO_AGENT_BROWSER_DIR=/work/home/.fullrepo-agent/browser -e FULLREPO_TEST_ENGINES=firefox,webkit \
      -w /work/src/cli/crates/fullrepo-server "$IMAGE" "$(cat "$ROOT/native-bin")" "${2:-browser_forms}" \
      >> "$ROOT/evidence/02-browser-linux.txt" 2>&1 || true
    tail -5 "$ROOT/evidence/02-browser-linux.txt"
    ;;
  teardown) # only what this run created; the image only if it was not there before
    docker rm -f "$RID-pg" "$RID-build" "$RID-install" "$RID-test" >/dev/null 2>&1 || true
    if grep -q "^ABSENT$" "$ROOT/image-before" 2>/dev/null; then docker rmi "$IMAGE" >/dev/null 2>&1 || true; fi
    echo "teardown: containers removed; $ROOT kept until its evidence is copied"
    ;;
esac
