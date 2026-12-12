#!/usr/bin/env bash
# S3.2 acceptance: release, distribution and update of FullRepo against a real local server.
#
# Uses two release builds made beforehand with release/build.sh (nothing is built here except the
# server and fullrepo-release when missing):
#   dist/<BETA>    e.g. 0.2.0-beta.1, the beta channel, at least macos-arm64 (+ linux-* for LINUX=1)
#   dist/<STABLE>  e.g. 0.2.0, the stable channel
# A fake identity provider, the Docker test PostgreSQL (isolated schema) and a temporary HOME; the
# user's ~/.fullrepo, ~/.fullrepo-agent, keychain and installed fr are never touched.
#
# Usage: deploy/s3.2-acceptance/run.sh
# Env:   STABLE=0.2.0 BETA=0.2.0-beta.1  KEEP=1 (keep the temp dir)
#        BREW=1   also install through a temporary local Homebrew tap (removed afterwards)
#        LINUX=1  also install and update inside linux/arm64 and linux/amd64 Debian containers
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CLI_DIR="$ROOT/cli"
HERE="$CLI_DIR/e2e"
PSQL="${PSQL:-$HERE/docker-psql.sh}"
DEFAULT_DATABASE_URL="postgres://fullrepo_user@localhost:55432/fullrepo_rs_test"
source "$HERE/docker-postgres.sh"
STABLE="${STABLE:-0.2.0}"
BETA="${BETA:-0.2.0-beta.1}"
PG_SCHEMA=""
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-s32.XXXXXX")"
WORK="$(cd "$WORK" && pwd -P)"
SERVER_PID=""; IDP_PID=""; FAKE_PID=""; FAILED=0; PASSED=(); TAP=""
REAL_HOME="$HOME"

log() { printf '\n== %s\n' "$*" >&2; }
ok() { PASSED+=("$1"); printf '  PASS %s\n' "$1" >&2; }
die() { printf '  FAIL %s\n' "$*" >&2; FAILED=1; exit 1; }
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
sha() { shasum -a 256 "$1" | cut -d ' ' -f 1; }

cleanup() {
  local rc=$?
  set +e
  [ -x "$HOME/.local/bin/fr" ] && FULLREPO_AGENT_HOME="$HOME/.fullrepo-agent" "$HOME/.local/bin/fr" agent stop >/dev/null 2>&1
  if [ -n "$TAP" ]; then
    HOME="$REAL_HOME" HOMEBREW_NO_AUTO_UPDATE=1 brew untrust --tap "$TAP" >/dev/null 2>&1
    HOME="$REAL_HOME" HOMEBREW_NO_AUTO_UPDATE=1 brew uninstall --force "$TAP/fullrepo" >/dev/null 2>&1
    HOME="$REAL_HOME" brew untap --force "$TAP" >/dev/null 2>&1
  fi
  [ -n "$FAKE_PID" ] && kill "$FAKE_PID" 2>/dev/null
  [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null && wait "$SERVER_PID" 2>/dev/null
  [ -n "$IDP_PID" ] && kill "$IDP_PID" 2>/dev/null
  [ -n "$PG_SCHEMA" ] && drop_test_schema >/dev/null 2>&1
  if [ $rc -ne 0 ] || [ $FAILED -ne 0 ]; then
    echo "---- server log ----" >&2; tail -n 40 "$WORK/server.log" 2>/dev/null >&2
    echo "---- agent log ----" >&2; tail -n 20 "$WORK/home/.fullrepo-agent/agent.log" 2>/dev/null >&2
  fi
  [ "${KEEP:-0}" = 1 ] && echo "kept $WORK" >&2 || rm -rf "$WORK"
  if [ $rc -eq 0 ]; then
    printf '\nS3.2 ACCEPTANCE OK (%d)\n' "${#PASSED[@]}" >&2; printf '  - %s\n' "${PASSED[@]}" >&2
  else
    printf '\nS3.2 ACCEPTANCE FAILED (exit %d)\n' "$rc" >&2
  fi
  exit $rc
}
trap cleanup EXIT INT TERM

for v in "$BETA" "$STABLE"; do
  [ -f "$ROOT/dist/$v/manifest.json" ] || die "dist/$v is missing: release/build.sh $v first"
done

log "build server and release tool (release profile)"
(cd "$CLI_DIR" && CARGO_INCREMENTAL=0 cargo build --release -q -p fullrepo-server -p fullrepo-release)
RELEASE="$CLI_DIR/target/release/fullrepo-release"
for v in "$BETA" "$STABLE"; do "$RELEASE" verify "$ROOT/dist/$v" >&2 || die "dist/$v does not verify"; done
ok "dist/$BETA and dist/$STABLE verify against manifest.json and SHA256SUMS"

log "postgres, identity provider, server (downloads repository 'downloads', runners and native on)"
ensure_test_postgres
E2E_DATABASE_URL="$DEFAULT_DATABASE_URL"
PG_SCHEMA="fullrepo_s32_$(uuidgen | tr '[:upper:]-' '[:lower:]_')"
create_test_schema "$PG_SCHEMA"
IDP_PORT="$(free_port)"
python3 "$HERE/fake_idp.py" "$IDP_PORT" release@example.com >/dev/null 2>&1 & IDP_PID=$!
for _ in $(seq 1 50); do curl -sf -o /dev/null "http://127.0.0.1:$IDP_PORT/realms/iso/protocol/openid-connect/certs" && break; sleep 0.1; done
PORT="$(free_port)"; URL="http://localhost:$PORT"
FULLREPO_PORT="$PORT" FULLREPO_DATABASE_URL="$E2E_DATABASE_URL?options=-csearch_path%3D$PG_SCHEMA%2Cpublic" \
FULLREPO_BLOB_PATH="$WORK/blobs" FULLREPO_AUTH_ISSUER="http://127.0.0.1:$IDP_PORT/realms/iso" \
FULLREPO_PUBLIC_BASE_URL="$URL" FULLREPO_AUTH_COOKIE_SECURE=false \
FULLREPO_RUNNERS_ENABLED=true FULLREPO_RUNNERS_SIGNING_KEY="$(openssl rand -base64 32)" \
FULLREPO_RUNNERS_NATIVE_ENABLED=true \
FULLREPO_RELEASES_DOWNLOADS_REPOSITORY=downloads FULLREPO_RELEASES_MINIMUM_CLIENT=0.2.0-0 \
  "$CLI_DIR/target/release/fullrepo-server" >"$WORK/server.log" 2>&1 & SERVER_PID=$!
for _ in $(seq 1 120); do
  [ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/auth/self" || true)" = 401 ] && break
  kill -0 "$SERVER_PID" 2>/dev/null || die "server exited"; sleep 0.5
done
version="$(curl -fsS "$URL/api/version")"
echo "  /api/version: $version" >&2
[ "$(jq -r .product <<<"$version")" = fullrepo ] && [ "$(jq -r .runnerProtocol <<<"$version")" = 1 ] \
  && [ "$(jq -r .downloads <<<"$version")" = true ] && [ "$(jq -r .minimumClient <<<"$version")" = 0.2.0-0 ] \
  || die "/api/version: $version"
[ "$(curl -fsS "$URL/api/downloads" | jq '.releases | length')" = 0 ] || die "downloads before the repository exists"
ok "/api/version anonymous (product, version, runner protocol, minimum client, downloads flag)"

log "downloads repository with release mode, publish $BETA and $STABLE"
JWT="$(curl -sf "http://127.0.0.1:$IDP_PORT/mint" | jq -r .access_token)"
api() { local m="$1" p="$2"; shift 2; curl -sS -X "$m" "$URL$p" -H "Authorization: Bearer $JWT" -H 'Content-Type: application/json' "$@"; }
api POST /api/repositories -d '{"name":"downloads","privateRepo":true,"defaultBranch":"main"}' -f >/dev/null || die "create repository"
TOKEN="$(api POST /api/auth/tokens -d '{"tokenName":"release","expiresInDays":1}' | jq -r .rawToken)"
[ -n "$TOKEN" ] && [ "$TOKEN" != null ] || die "token"
export HOME="$WORK/home"; mkdir -p "$HOME"
export FULLREPO_NO_KEYRING=1
SRC_FR="$CLI_DIR/target/release/fr"
[ -x "$SRC_FR" ] || (cd "$CLI_DIR" && CARGO_INCREMENTAL=0 cargo build --release -q -p fullrepo-cli --bin fr)
(
  export FULLREPO_EMAIL=release@example.com FULLREPO_TOKEN="$TOKEN"
  cd "$WORK" && "$SRC_FR" clone "$URL" downloads dl >/dev/null 2>&1
  cd dl && printf '# FullRepo downloads\n' >README.md && "$SRC_FR" add -A >/dev/null \
    && "$SRC_FR" commit -m "downloads repository" >/dev/null && "$SRC_FR" push >/dev/null 2>&1
) || die "first commit of the downloads repository"
api PUT /api/repositories/downloads/settings -d '{"releaseEnabled":true}' -f >/dev/null || die "release mode"
# Anonymous: published nothing yet.
[ "$(curl -s "$URL/api/downloads" | jq -r '.releases | length')" = 0 ] || die "downloads should be empty"
for v in "$BETA" "$STABLE"; do
  FULLREPO_EMAIL=release@example.com FULLREPO_TOKEN="$TOKEN" "$RELEASE" publish "$ROOT/dist/$v" --server "$URL" --repository downloads \
    >"$WORK/publish-$v.txt" 2>&1 || { cat "$WORK/publish-$v.txt" >&2; die "publish $v"; }
done
FULLREPO_EMAIL=release@example.com FULLREPO_TOKEN="$TOKEN" "$RELEASE" publish "$ROOT/dist/$STABLE" --server "$URL" --repository downloads \
  >"$WORK/republish.txt" 2>&1 || { cat "$WORK/republish.txt" >&2; die "republishing $STABLE should be idempotent"; }
grep -q "uploaded" "$WORK/republish.txt" && die "republish uploaded again"
grep -c "present" "$WORK/republish.txt" >/dev/null || die "republish: $(cat "$WORK/republish.txt")"
sed 's/^/  /' "$WORK/publish-$STABLE.txt" >&2
ok "publish $BETA (beta) and $STABLE (stable) with fullrepo-release; publishing again uploads nothing"

overview="$(curl -fsS "$URL/api/downloads")"
[ "$(jq -r .latest.stable <<<"$overview")" = "$STABLE" ] && [ "$(jq -r .latest.beta <<<"$overview")" = "$STABLE" ] \
  || die "latest: $(jq -c .latest <<<"$overview")"
manifest="$(curl -fsS "$URL/api/downloads/manifest?version=$BETA")"
[ "$(jq -r .channel <<<"$manifest")" = beta ] || die "beta manifest: $manifest"
# Every artifact downloaded anonymously matches the local dist byte for byte.
for name in $(jq -r '.artifacts[].name' "$ROOT/dist/$STABLE/manifest.json"); do
  curl -fsS -o "$WORK/dl.$name" "$URL/api/downloads/$STABLE/$name" || die "download $name"
  [ "$(sha "$WORK/dl.$name")" = "$(sha "$ROOT/dist/$STABLE/$name")" ] || die "$name differs"
done
curl -fsS -o "$WORK/SHA256SUMS" "$URL/api/downloads/$STABLE/SHA256SUMS"
(cd "$WORK" && sed 's/  /  dl./' SHA256SUMS | shasum -a 256 -c - >/dev/null) || die "SHA256SUMS -c"
line="$(curl -fsS "$URL/api/downloads/resolve?os=linux&arch=arm64&channel=stable")"
set -- $line; [ "$1" = "$STABLE" ] && [ "$2" = "fr-$STABLE-linux-arm64.tar.gz" ] || die "resolve: $line"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/downloads/resolve?os=windows&arch=arm64")" = 404 ] || die "windows arm64 resolved"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/repositories/downloads/releases")" = 401 ] || die "repository releases are not public"
ok "anonymous overview, manifest, resolve, every artifact byte-identical, shasum -c; repository API stays private"

log "install.sh into a temporary HOME (beta channel)"
curl -fsS "$URL/install.sh" >"$WORK/install.sh"
grep -q "DEFAULT_SERVER='$URL'" "$WORK/install.sh" || die "install.sh without the server address"
FULLREPO_CHANNEL=beta FULLREPO_VERSION="$BETA" sh "$WORK/install.sh" >"$WORK/install.out" 2>&1 \
  || { cat "$WORK/install.out" >&2; die "install.sh"; }
sed 's/^/  /' "$WORK/install.out" >&2
FR="$HOME/.local/bin/fr"
[ "$("$FR" --version)" = "fr $BETA" ] || die "installed: $("$FR" --version)"
[ "$(readlink "$HOME/.local/bin/fullrepo")" = fr ] || die "fullrepo link"
[ "$(jq -r .channel "$HOME/.fullrepo/update.json")" = beta ] || die "update.json"
ok "curl $URL/install.sh | sh: fr $BETA, SHA-256 verified, fullrepo -> fr, update settings written"

log "credentials and a running native agent"
"$FR" login "$URL" --no-browser >"$WORK/out" 2>"$WORK/err" || { cat "$WORK/err" >&2; die "login"; }
PROJECT="$WORK/projects/app"; mkdir -p "$PROJECT"
"$FR" agent setup --server "$URL" --repository downloads --name s32-device --no-browser >"$WORK/out" 2>"$WORK/err" \
  || { cat "$WORK/out" "$WORK/err" >&2; die "agent setup"; }
"$FR" agent share "$PROJECT" --repository downloads --allow-pty >/dev/null || die "share"
"$FR" agent start >/dev/null || die "agent start"
agent_version() { "$FR" agent status --json | jq -r .version; }
[ "$(agent_version)" = "$BETA" ] || die "agent status: $("$FR" agent status)"
keep_hashes() { for f in "$HOME/.fullrepo/credentials.json" "$HOME/.fullrepo-agent/identity.key" "$HOME/.fullrepo-agent/config.json"; do sha "$f"; done | tr '\n' ' '; }
BEFORE="$(keep_hashes)"
AI="$(api POST /api/auth/tokens -d '{"tokenName":"s32 ai","kind":"ai"}' | jq -r .rawToken)"
mcp() {
  local answer
  answer="$(curl -sf -X POST "$URL/mcp" -H "Authorization: Bearer $AI" -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2}}")"
  [ "$(jq -r .result.isError <<<"$answer")" = false ] || { echo "$answer" >&2; die "$1"; }
  jq -c .result.structuredContent <<<"$answer"
}
for _ in $(seq 1 50); do
  devices="$(mcp list_runners '{"repo":"downloads"}')"
  [ "$(jq -r '.runners[0].status' <<<"$devices")" = online ] && break; sleep 0.2
done
DEVICE="$(jq -r '.runners[0].id' <<<"$devices")"
[ "$(jq -r '.runners[0].version' <<<"$devices")" = "$BETA" ] || die "device version on the server: $devices"
SESSION="$(mcp create_workspace "{\"repo\":\"downloads\",\"runnerId\":\"$DEVICE\",\"project\":\"app\"}" | jq -r .id)"
SESSION_ARGS="{\"repo\":\"downloads\",\"workspaceId\":\"$SESSION\"}"
for _ in $(seq 1 25); do
  [ "$(mcp get_workspace "$SESSION_ARGS" | jq -r .status)" = ready ] && break; sleep 0.2
done
[ "$(mcp get_workspace "$SESSION_ARGS" | jq -r .status)" = ready ] || die "session not ready"
ok "login, agent set up and running fr $BETA; the server records the device version $BETA"

log "fr self-update: beta channel receives stable $STABLE; the running command survives the agent restart"
"$FR" self-update --check >"$WORK/check.txt" || die "check"
sed 's/^/  /' "$WORK/check.txt" >&2
grep -q "Available : fr $STABLE" "$WORK/check.txt" && grep -q "Fits      : yes" "$WORK/check.txt" \
  && grep -q "update available" "$WORK/check.txt" || die "check output"
EXEC="$(mcp start_execution "{\"repo\":\"downloads\",\"workspaceId\":\"$SESSION\",\"command\":\"sleep 4; echo survived >> survived.txt; echo survived\"}" | jq -r .id)"
sleep 1
"$FR" self-update >"$WORK/update.txt" 2>&1 || { cat "$WORK/update.txt" >&2; die "self-update"; }
sed 's/^/  /' "$WORK/update.txt" >&2
[ "$("$FR" --version)" = "fr $STABLE" ] || die "after update: $("$FR" --version)"
[ "$("$HOME/.local/bin/fr.previous" --version)" = "fr $BETA" ] || die "fr.previous"
[ "$("$HOME/.local/bin/fullrepo" --version)" = "fr $STABLE" ] || die "fullrepo link after update"
for _ in $(seq 1 20); do
  state="$(mcp get_execution "{\"repo\":\"downloads\",\"executionId\":\"$EXEC\",\"waitSeconds\":5}")"
  [ "$(jq -r .status <<<"$state")" != running ] && break
done
[ "$(jq -r .status <<<"$state")" = completed ] && [ "$(jq -r .exitCode <<<"$state")" = 0 ] || die "command: $state"
[ "$(wc -l <"$PROJECT/survived.txt" | tr -d ' ')" = 1 ] || die "the command ran more than once"
[ "$(agent_version)" = "$STABLE" ] || die "agent after update: $("$FR" agent status)"
for _ in $(seq 1 50); do
  [ "$(mcp list_runners '{"repo":"downloads"}' | jq -r '.runners[0].version')" = "$STABLE" ] && break; sleep 0.2
done
[ "$(mcp list_runners '{"repo":"downloads"}' | jq -r '.runners[0].version')" = "$STABLE" ] || die "server still records the old version"
[ "$(keep_hashes)" = "$BEFORE" ] || die "credentials or agent configuration changed"
echo "  command across the update: $(jq -c '{status,exitCode,recovered,logTail}' <<<"$state")" >&2
ok "self-update $BETA -> $STABLE: verified, fr.previous kept, agent restarted on $STABLE, command ran once, credentials and agent configuration byte-identical"

"$FR" self-update | grep -q "up to date" || die "second update"
ok "self-update again: up to date"

log "rollback and forward"
"$FR" self-update --rollback >"$WORK/rb.txt" 2>&1 || { cat "$WORK/rb.txt" >&2; die "rollback"; }
sed 's/^/  /' "$WORK/rb.txt" >&2
[ "$("$FR" --version)" = "fr $BETA" ] && [ "$("$HOME/.local/bin/fr.previous" --version)" = "fr $STABLE" ] || die "after rollback"
[ "$(agent_version)" = "$BETA" ] || die "agent after rollback: $("$FR" agent status)"
"$FR" self-update --rollback >/dev/null 2>&1 || die "second rollback"
[ "$("$FR" --version)" = "fr $STABLE" ] || die "after second rollback"
[ "$(keep_hashes)" = "$BEFORE" ] || die "credentials or agent configuration changed by rollback"
ok "rollback to $BETA (agent follows), rollback again to $STABLE; credentials untouched"

log "downgrade, channels, compatibility"
"$FR" self-update --version "$BETA" >"$WORK/out" 2>&1 && die "downgrade without --allow-downgrade"
grep -q "allow-downgrade" "$WORK/out" || die "downgrade message: $(cat "$WORK/out")"
"$FR" self-update --channel stable --check | grep -q "Available : fr $STABLE" || die "stable channel"
[ "$(jq -r .channel "$HOME/.fullrepo/update.json")" = stable ] || die "channel not remembered"
ok "downgrade refused without --allow-downgrade; --channel switches and is remembered"

log "integrity: a tampered manifest or archive is refused and nothing changes"
FAKE="$WORK/fake"; mkdir -p "$FAKE/api/downloads"
curl -fsS "$URL/api/version" >"$FAKE/api/version"
curl -fsS "$URL/api/downloads/manifest?channel=stable" \
  | jq --arg v "9.9.9" '.version=$v | .artifacts |= map(.sha256 = ("0" * 64))' >"$FAKE/api/downloads/manifest"
FAKE_PORT="$(free_port)"
(cd "$FAKE" && exec python3 -m http.server "$FAKE_PORT" --bind 127.0.0.1 >/dev/null 2>&1) & FAKE_PID=$!
for _ in $(seq 1 50); do curl -sf -o /dev/null "http://127.0.0.1:$FAKE_PORT/api/version" && break; sleep 0.1; done
before_bin="$(sha "$FR")"
"$FR" self-update --server "http://127.0.0.1:$FAKE_PORT" --channel stable >"$WORK/out" 2>&1 && die "tampered manifest accepted"
echo "  self-update: $(tail -n 1 "$WORK/out")" >&2
[ "$(sha "$FR")" = "$before_bin" ] || die "binary changed after a failed update"
ls -a "$HOME/.local/bin" | grep -q '^\.fr-update' && die "staging directory left behind"
# install.sh with a wrong checksum.
# The real archive and its real size, a wrong SHA-256: only the hash check can catch it.
printf '%s fr-%s-macos-arm64.tar.gz %s %s %s/api/downloads/%s/fr-%s-macos-arm64.tar.gz\n' \
  "$STABLE" "$STABLE" "$(wc -c <"$ROOT/dist/$STABLE/fr-$STABLE-macos-arm64.tar.gz" | tr -d ' ')" \
  "$(printf '0%.0s' $(seq 64))" "$URL" "$STABLE" "$STABLE" >"$FAKE/api/downloads/resolve"
FULLREPO_SERVER="http://127.0.0.1:$FAKE_PORT" FULLREPO_INSTALL_DIR="$WORK/tampered" sh "$WORK/install.sh" >"$WORK/out" 2>&1 \
  && die "install.sh accepted a wrong checksum"
echo "  install.sh: $(tail -n 1 "$WORK/out")" >&2
grep -q "SHA-256 mismatch" "$WORK/out" || die "install.sh failed for another reason: $(cat "$WORK/out")"
[ ! -e "$WORK/tampered/fr" ] || die "install.sh installed a tampered download"
kill "$FAKE_PID"; FAKE_PID=""
"$FR" self-update --server "$URL" --channel stable --check >/dev/null || die "back to the real server"
ok "tampered manifest (self-update) and wrong checksum (install.sh) refused; binary unchanged, nothing left behind"

log "withdraw $STABLE: stable has nothing, beta falls back to $BETA"
api DELETE "/api/repositories/downloads/releases/$STABLE/publish" -f >/dev/null || die "withdraw"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/downloads/manifest?channel=stable")" = 404 ] || die "stable after withdraw"
[ "$(curl -fsS "$URL/api/downloads/manifest?channel=beta" | jq -r .version)" = "$BETA" ] || die "beta after withdraw"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$URL/api/downloads/$STABLE/fr-$STABLE-macos-arm64.tar.gz")" = 404 ] || die "withdrawn asset still public"
api POST "/api/repositories/downloads/releases/$STABLE/publish" -f >/dev/null || die "publish again"
[ "$(curl -fsS "$URL/api/downloads/manifest?channel=stable" | jq -r .version)" = "$STABLE" ] || die "stable after republish"
ok "withdraw hides $STABLE (assets kept), publishing again restores it"

log "VS Code extension artifact"
VSIX="$(jq -r '.artifacts[] | select(.component=="vscode") | .name' "$ROOT/dist/$STABLE/manifest.json")"
[ -n "$VSIX" ] || die "no VSIX in $STABLE"
unzip -p "$ROOT/dist/$STABLE/$VSIX" extension/package.json | jq -e '.fullrepo.minimumCliVersion and .version' >/dev/null || die "VSIX package.json"
ok "$VSIX is in the release and carries its minimum CLI version"

log "Intel macOS build under Rosetta"
X86="$WORK/x86"; mkdir -p "$X86"
tar -xzf "$ROOT/dist/$STABLE/fr-$STABLE-macos-x86_64.tar.gz" -C "$X86"
file "$X86/fr" | grep -q x86_64 || die "not an x86_64 binary"
if /usr/bin/arch -x86_64 /usr/bin/true 2>/dev/null; then
  [ "$(/usr/bin/arch -x86_64 "$X86/fr" --version)" = "fr $STABLE" ] || die "x86_64 --version"
  (mkdir -p "$X86/repo" && cd "$X86/repo" && /usr/bin/arch -x86_64 "$X86/fr" init >/dev/null && echo x >f \
    && /usr/bin/arch -x86_64 "$X86/fr" add -A >/dev/null && /usr/bin/arch -x86_64 "$X86/fr" commit -m x >/dev/null) || die "x86_64 init/commit"
  /usr/bin/arch -x86_64 "$X86/fr" agent --help >/dev/null || die "x86_64 agent"
  ok "macos-x86_64 fr runs under Rosetta: --version, init/add/commit, agent present"
fi

if [ "${BREW:-0}" = 1 ]; then
  log "Homebrew: temporary local tap from the server's formula"
  TAP="fullrepo-s32/test$$"
  BREW_ENV=(env HOME="$REAL_HOME" HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_ENV_HINTS=1)
  # tap-new turns developer mode on; put it back as it was.
  DEV_WAS_ON=0; "${BREW_ENV[@]}" brew developer 2>/dev/null | grep -q "mode is enabled" && DEV_WAS_ON=1
  "${BREW_ENV[@]}" brew tap-new --no-git "$TAP" >/dev/null 2>&1 || die "tap-new"
  [ "$DEV_WAS_ON" = 1 ] || "${BREW_ENV[@]}" brew developer off >/dev/null 2>&1
  TAP_DIR="$("${BREW_ENV[@]}" brew --repository "$TAP")"
  curl -fsS "$URL/api/downloads/homebrew/fullrepo.rb" >"$TAP_DIR/Formula/fullrepo.rb" || die "formula"
  # recent Homebrew (7.0 here) loads third-party taps only when trusted (removed again in cleanup).
  "${BREW_ENV[@]}" brew trust --tap "$TAP" >/dev/null 2>&1 || die "brew trust"
  ruby -c "$TAP_DIR/Formula/fullrepo.rb" >/dev/null || die "formula syntax"
  "${BREW_ENV[@]}" brew fetch "$TAP/fullrepo" >"$WORK/brew-fetch.txt" 2>&1 || { cat "$WORK/brew-fetch.txt" >&2; die "brew fetch"; }
  grep -E "SHA256|Downloaded|Formula fullrepo" "$WORK/brew-fetch.txt" | sed 's/^/  /' >&2
  ok "Homebrew formula from the server: valid Ruby, brew fetch downloads the macos-arm64 archive and verifies its SHA-256"
  if "${BREW_ENV[@]}" brew install "$TAP/fullrepo" >"$WORK/brew.txt" 2>&1; then
    BREW_FR="$("${BREW_ENV[@]}" brew --prefix)/bin/fr"
    [ "$("$BREW_FR" --version)" = "fr $STABLE" ] || die "brew fr: $("$BREW_FR" --version)"
    [ "$("$("${BREW_ENV[@]}" brew --prefix)/bin/fullrepo" --version)" = "fr $STABLE" ] || die "brew fullrepo"
    "${BREW_ENV[@]}" brew test "$TAP/fullrepo" >/dev/null 2>&1 || die "brew test"
    "$BREW_FR" self-update --server "$URL" 2>&1 | grep -q "brew upgrade" || die "self-update should defer to brew"
    "${BREW_ENV[@]}" brew uninstall "$TAP/fullrepo" >/dev/null || die "brew uninstall"
    ok "brew install from a local tap; brew test; self-update defers to brew; uninstalled"
  elif grep -q "Command Line Tools are too outdated" "$WORK/brew.txt"; then
    printf '  BLOCKED brew install: Homebrew refuses every formula without a bottle while the Command Line Tools are older than this macOS needs (an environment precondition, not FullRepo):\n' >&2
    grep -E "Error|download the Command Line Tools" "$WORK/brew.txt" | sed 's/^/    /' >&2
  else
    cat "$WORK/brew.txt" >&2; die "brew install"
  fi
  "${BREW_ENV[@]}" brew untrust --tap "$TAP" >/dev/null 2>&1 || die "untrust"
  "${BREW_ENV[@]}" brew untap --force "$TAP" >/dev/null 2>&1 || die "untap"
  TAP=""
fi

if [ "${LINUX:-0}" = 1 ]; then
  log "Linux containers (Debian bookworm): install.sh, fr, self-update, rollback"
  for platform in linux/arm64 linux/amd64; do
    # The server announces http://localhost:<port>; inside the container that port is forwarded to
    # the Mac (host.docker.internal), so the URLs work unchanged and count as loopback.
    docker run --rm --platform "$platform" \
      -e URL="$URL" -e PORT="$PORT" -e BETA="$BETA" -e STABLE="$STABLE" -e FULLREPO_NO_KEYRING=1 \
      debian:bookworm-slim sh -c '
        set -e
        apt-get update -qq >/dev/null && apt-get install -y -qq curl ca-certificates socat >/dev/null 2>&1
        socat TCP-LISTEN:$PORT,fork,reuseaddr,bind=127.0.0.1 TCP:host.docker.internal:$PORT &
        sleep 1
        echo "  $(uname -m) glibc $(ldd --version | head -n 1 | rev | cut -d " " -f 1 | rev)"
        curl -fsS "$URL/install.sh" | FULLREPO_CHANNEL=beta FULLREPO_VERSION="$BETA" sh >/dev/null
        export PATH="$HOME/.local/bin:$PATH"
        test "$(fr --version)" = "fr $BETA"
        mkdir /tmp/r && cd /tmp/r && fr init >/dev/null && echo x > f && fr add -A >/dev/null && fr commit -m x >/dev/null
        fr agent --help >/dev/null
        fr self-update >/dev/null
        test "$(fr --version)" = "fr $STABLE"
        fr self-update --rollback >/dev/null
        test "$(fr --version)" = "fr $BETA"
        echo "  OK"
      ' >&2 || die "$platform"
    ok "$platform: install.sh ($BETA), init/add/commit, agent present, self-update to $STABLE, rollback"
  done
fi
