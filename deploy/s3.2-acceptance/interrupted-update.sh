#!/usr/bin/env bash
# S3.2 review: an update killed while downloading leaves the installed fr working, and the next update
# removes the leftovers and succeeds. Uses dist/0.2.0-beta.1 (installed) and dist/0.2.0 (offered by a
# local slow server that serves the real archive and manifest). Needs the self-update code under test
# in the installed binary: build it first with FULLREPO_BUILD_VERSION=0.2.0-review.1 (so 0.2.0 is newer).
set -euo pipefail
export LC_ALL=C LANG=C
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-interrupt.XXXXXX")"; WORK="$(cd "$WORK" && pwd -P)"
PID=""
trap '[ -n "$PID" ] && kill $PID 2>/dev/null; rm -rf "$WORK"' EXIT
ok() { printf '  PASS %s\n' "$1"; }
die() { printf '  FAIL %s\n' "$1"; exit 1; }
export HOME="$WORK/home" FULLREPO_NO_KEYRING=1; mkdir -p "$HOME" "$WORK/bin" "$WORK/srv"
cp "$ROOT/cli/target/release/fr" "$WORK/bin/fr"
FR="$WORK/bin/fr"; BEFORE="$("$FR" --version)"; SUM="$(shasum -a 256 "$FR" | cut -d' ' -f1)"
ARCHIVE="$ROOT/dist/0.2.0/fr-0.2.0-macos-arm64.tar.gz"
PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
URL="http://127.0.0.1:$PORT"
jq --arg u "$URL" '.artifacts |= map(.url = ($u + "/archive/" + .name))' "$ROOT/dist/0.2.0/manifest.json" > "$WORK/srv/manifest.json"
printf '{"product":"fullrepo","version":"0.2.0","runnerProtocol":1,"minimumClient":"0.1.0","downloads":true}' > "$WORK/srv/version.json"
cat > "$WORK/server.py" <<'PY'
import http.server, sys, time, os
root, archive, delay = sys.argv[2], sys.argv[3], float(sys.argv[4])
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, body, kind, slow=False):
        self.send_response(200); self.send_header("Content-Type", kind); self.send_header("Content-Length", str(len(body))); self.end_headers()
        step = 65536
        for i in range(0, len(body), step):
            self.wfile.write(body[i:i+step]); self.wfile.flush()
            if slow and os.path.exists(os.path.join(root, "slow")): time.sleep(delay)
    def do_GET(self):
        p = self.path.split("?")[0]
        if p == "/api/version": self.send(open(root + "/version.json", "rb").read(), "application/json")
        elif p == "/api/downloads/manifest": self.send(open(root + "/manifest.json", "rb").read(), "application/json")
        elif p.startswith("/archive/"): self.send(open(archive, "rb").read(), "application/gzip", slow=True)
        else: self.send_error(404)
http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
PY
touch "$WORK/srv/slow"
python3 "$WORK/server.py" "$PORT" "$WORK/srv" "$ARCHIVE" 0.2 2>/dev/null & PID=$!
for _ in $(seq 1 50); do curl -sf -o /dev/null "$URL/api/version" && break; sleep 0.1; done
echo "installed: $BEFORE"
"$FR" self-update --server "$URL" --channel stable --allow-downgrade >"$WORK/out" 2>&1 & UPD=$!
sleep 3
kill -9 "$UPD" 2>/dev/null || die "the update finished before it could be interrupted"
wait "$UPD" 2>/dev/null || true
[ "$("$FR" --version)" = "$BEFORE" ] || die "fr changed or broken after the kill"
[ "$(shasum -a 256 "$FR" | cut -d' ' -f1)" = "$SUM" ] || die "fr bytes changed"
ls -a "$WORK/bin" | grep -q '^\.fr-update-' || die "expected a staging leftover to clean"
echo "after kill -9 during download: $("$FR" --version), leftovers: $(ls -a "$WORK/bin" | grep '^\.fr' | tr '\n' ' ')"
ok "update killed during the download: fr unchanged and runs"
# Age the leftover past the 10-minute threshold, then update for real.
for f in "$WORK"/bin/.fr-update-*; do touch -t 202001010000 "$f"; done
rm "$WORK/srv/slow"
"$FR" self-update --server "$URL" --channel stable --allow-downgrade --no-agent-restart >"$WORK/out" 2>&1 || { cat "$WORK/out"; die "second update"; }
[ "$("$FR" --version)" = "fr 0.2.0" ] || die "not updated: $("$FR" --version)"
[ "$("$WORK/bin/fr.previous" --version)" = "$BEFORE" ] || die "fr.previous"
ls -a "$WORK/bin" | grep -q '^\.fr-' && die "leftovers remain: $(ls -a "$WORK/bin")"
ok "next update removes the stale leftover and installs fr 0.2.0; fr.previous = $BEFORE"
"$FR" self-update --rollback --no-agent-restart >/dev/null || die "rollback"
[ "$("$FR" --version)" = "$BEFORE" ] && [ "$("$WORK/bin/fr.previous" --version)" = "fr 0.2.0" ] || die "after rollback"
ls -a "$WORK/bin" | grep -q '^\.fr-' && die "rollback left temporary files"
ok "rollback (copy + single rename) back to $BEFORE, no temporary files left"
