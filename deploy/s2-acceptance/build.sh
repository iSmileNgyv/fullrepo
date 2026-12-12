#!/usr/bin/env bash
# Builds the test binaries, the runner and the release server in rust:1-bookworm (the production
# build image), with paths equal to the host's so the test binaries run on the host afterwards.
# Source: an unpacked `git archive` in /var/tmp/$RID/src; optionally the previous release in src-prev.
set -euo pipefail
: "${RID:?set RID}"
ROOT="/var/tmp/$RID"
mkdir -p "$ROOT/cargo-registry" "$ROOT/src-prev"
docker run --rm --name "$RID-build" --label "fullrepo.s2-acceptance=$RID" \
  --cpus=6 --memory=12g --pids-limit=4096 \
  -v "$ROOT/src:$ROOT/src" -v "$ROOT/src-prev:$ROOT/src-prev" -v "$ROOT/cargo-registry:/usr/local/cargo/registry" \
  -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0 -e CARGO_INCREMENTAL=0 \
  -w "$ROOT/src/cli" rust:1-bookworm bash -euo pipefail -c '
    rustc --version
    # keyring (fr CLI credentials) links libdbus on Linux.
    apt-get update -qq && apt-get install -y -qq --no-install-recommends libdbus-1-dev pkg-config >/dev/null
    cargo build --locked -p fullrepo-runner
    cargo build --locked --release -p fullrepo-server -p fullrepo-runner
    cargo test --locked --workspace --no-run --message-format=json > ../tests-cli.json
    cd ../contract-tests && cargo test --locked --no-run --message-format=json > ../tests-contract.json
    # The previous release (rollback check, run-tests.sh rollback), if its source is there.
    if [ -d ../../src-prev/cli ]; then
      cd ../../src-prev/cli && cargo build --locked --release -p fullrepo-server
    fi'
python3 - "$ROOT/src" <<'PY'
import json, sys, os
root = sys.argv[1]
for name in ("cli", "contract"):
    with open(f"{root}/tests-{name}.json") as source, open(f"{root}/tests-{name}.txt", "w") as out:
        for line in source:
            try:
                item = json.loads(line)
            except ValueError:
                continue
            if item.get("reason") == "compiler-artifact" and item.get("executable") and item["profile"]["test"]:
                out.write(f'{item["executable"]}\t{os.path.dirname(item["manifest_path"])}\t{item["target"]["name"]}\t{item["target"]["kind"][0]}\n')
PY
wc -l "$ROOT/src/tests-cli.txt" "$ROOT/src/tests-contract.txt"
du -sh "$ROOT"
