#!/usr/bin/env bash
# Performance check for DESIGN §4: 20k files / ~200 MB, release build, warm cache.
# Usage: crates/fullrepo-cli/bench.sh [files] [bytes-per-file]
set -euo pipefail

FILES=${1:-20000}
SIZE=${2:-10240}
HERE="$(cd "$(dirname "$0")" && pwd)"
WS="$(cd "$HERE/../.." && pwd)"

export PATH="$HOME/.cargo/bin:$PATH"
(cd "$WS" && cargo build --release -q -p fullrepo-cli)
BIN="$WS/target/release/fullrepo"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-bench.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
cd "$TMP"

echo "creating $FILES files x $SIZE bytes in $TMP ..."
python3 -I - "$FILES" "$SIZE" <<'PY'
import os, sys
n, size = int(sys.argv[1]), int(sys.argv[2])
per_dir = 100
seed = os.urandom(size * 2)
for i in range(n):
    d = "d%03d/s%02d" % (i // per_dir // 10, (i // per_dir) % 10)
    os.makedirs(d, exist_ok=True)
    off = (i * 7919) % size
    with open("%s/f%05d.txt" % (d, i), "wb") as f:
        f.write(b"%d\n" % i + seed[off:off + size])
PY
du -sh . | awk '{print "tree size: " $1}'

# best-of-N with an in-process timer (avoids python start-up noise)
best() {
  local label=$1; local n=$2; shift 2
  python3 -I - "$label" "$n" "$@" <<'PY'
import subprocess, sys, time
label, n, cmd = sys.argv[1], int(sys.argv[2]), sys.argv[3:]
ts = []
for _ in range(n):
    s = time.perf_counter_ns()
    subprocess.run(cmd, stdout=subprocess.DEVNULL, check=True)
    ts.append((time.perf_counter_ns() - s) / 1e6)
ts.sort()
if n == 1:
    print("%-34s %8.1f ms" % (label, ts[0]))
else:
    print("%-34s %8.1f ms (best of %d, median %.1f)" % (label, ts[0], n, ts[len(ts)//2]))
PY
}

# t <label> <cmd...> : run once, print wall time
t() {
  local label=$1; shift
  best "$label" 1 "$@"
}


t "init" "$BIN" init
t "add -A (first time)" "$BIN" add -A
t "commit" "$BIN" commit -m initial
"$BIN" status >/dev/null   # first status may refresh racy entries once
best "status (no change)" 10 "$BIN" status
echo "changed" >> d000/s00/f00000.txt
best "status (1 change)" 10 "$BIN" status
"$BIN" add -A >/dev/null; "$BIN" commit -m one >/dev/null
best "--version (process start-up)" 20 "$BIN" --version

"$BIN" checkout -b other >/dev/null
for i in $(seq 0 99); do
  f=$(printf "d%03d/s%02d/f%05d.txt" $(( i*150/100/10 )) $(( (i*150/100) % 10 )) $(( i*150 )))
  echo "branch change $i" >> "$f"
done
"$BIN" add -A >/dev/null; "$BIN" commit -m "100 changes" >/dev/null
t "checkout main (100 files differ)" "$BIN" checkout main
t "checkout other (100 files differ)" "$BIN" checkout other
best "status after checkout" 5 "$BIN" status
"$BIN" fsck -q
echo "fsck ok"
