#!/usr/bin/env bash
# Rebuilds only the workspaces test binary after a test change (see build.sh).
set -euo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"
docker run --rm --name "$RID-build" --label "fullrepo.s2-acceptance=$RID" --cpus=6 --memory=12g --pids-limit=4096 \
  -v "$ROOT/src:$ROOT/src" -v "$ROOT/cargo-registry:/usr/local/cargo/registry" \
  -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0 -e CARGO_INCREMENTAL=0 \
  -w "$ROOT/src/cli" rust:1-bookworm bash -euo pipefail -c '
    apt-get update -qq && apt-get install -y -qq --no-install-recommends libdbus-1-dev pkg-config >/dev/null
    cargo build --locked --release -p fullrepo-runner -p fullrepo-server
    cargo test --locked -p fullrepo-server --test workspaces --no-run 2>&1 | tail -2'
# The new binary replaces the old one in the list run-tests.sh reads.
new=$(ls -t "$ROOT"/src/cli/target/debug/build/fullrepo-server/*/out/workspaces-* | grep -v '\.d$' | head -1)
awk -F'\t' -v OFS='\t' -v new="$new" '$3=="workspaces"{$1=new} {print}' "$ROOT/src/tests-cli.txt" > "$ROOT/src/tests-cli.tmp"
mv "$ROOT/src/tests-cli.tmp" "$ROOT/src/tests-cli.txt"
