#!/bin/sh
# FullRepo CLI installer (fr, with the native agent on macOS and Linux).
# Served by a FullRepo server at /install.sh:  curl -fsSL https://<server>/install.sh | sh
#
# Environment:
#   FULLREPO_SERVER       server to install from (default: the server that served this script)
#   FULLREPO_CHANNEL      stable (default) or beta
#   FULLREPO_VERSION      an exact version instead of the newest on the channel
#   FULLREPO_INSTALL_DIR  where fr goes (default: ~/.local/bin)
#
# The archive's size and SHA-256 are checked against the server's release manifest, and the new
# binary must report the expected version before it replaces anything. The binary it replaces is
# kept as fr.previous (`fr self-update --rollback`). Credentials (~/.fullrepo) and the agent's
# configuration (~/.fullrepo-agent) are not touched.
set -eu

DEFAULT_SERVER='__FULLREPO_SERVER__'
SERVER="${FULLREPO_SERVER:-$DEFAULT_SERVER}"
SERVER="${SERVER%/}"
CHANNEL="${FULLREPO_CHANNEL:-stable}"
VERSION="${FULLREPO_VERSION:-}"
INSTALL_DIR="${FULLREPO_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
fail() { printf 'fullrepo install: %s\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || fail "curl is required"
command -v tar >/dev/null 2>&1 || fail "tar is required"

case "$(uname -s)" in
  Darwin) OS=macos ;;
  Linux) OS=linux ;;
  *) fail "unsupported system $(uname -s); on Windows download the CLI archive from $SERVER/api/downloads" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) ARCH=arm64 ;;
  x86_64 | amd64) ARCH=x86_64 ;;
  *) fail "unsupported processor $(uname -m)" ;;
esac
# A shell under Rosetta reports x86_64 on Apple silicon; install the native build.
if [ "$OS" = macos ] && [ "$ARCH" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ]; then
  ARCH=arm64
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "sha256sum or shasum is required"
fi

QUERY="component=cli&os=$OS&arch=$ARCH&channel=$CHANNEL"
[ -n "$VERSION" ] && QUERY="$QUERY&version=$VERSION"
LINE="$(curl -fsS "$SERVER/api/downloads/resolve?$QUERY")" || fail "no $CHANNEL release for $OS $ARCH on $SERVER"
set -f   # split the line into fields without expanding patterns in it
set -- $LINE
set +f
[ "$#" -eq 5 ] || fail "unexpected answer from $SERVER: $LINE"
NEW_VERSION="$1"; NAME="$2"; SIZE="$3"; SHA="$4"; URL="$5"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/fullrepo-install.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT INT TERM
say "Downloading $NAME ($SIZE bytes) from $SERVER"
curl -fsS -o "$TMP/$NAME" "$URL" || fail "download failed: $URL"
GOT_SIZE="$(wc -c < "$TMP/$NAME" | tr -d ' ')"
[ "$GOT_SIZE" = "$SIZE" ] || fail "size mismatch: $GOT_SIZE bytes, expected $SIZE"
GOT_SHA="$(sha256 "$TMP/$NAME")"
[ "$GOT_SHA" = "$SHA" ] || fail "SHA-256 mismatch: $GOT_SHA, expected $SHA"
say "SHA-256 verified: $SHA"

mkdir "$TMP/x"
tar -xzf "$TMP/$NAME" -C "$TMP/x" fr || fail "the archive has no fr binary"
[ -f "$TMP/x/fr" ] && [ ! -L "$TMP/x/fr" ] || fail "the archive's fr is not a regular file"
chmod 0755 "$TMP/x/fr"
REPORTED="$("$TMP/x/fr" --version 2>/dev/null || true)"
[ "$REPORTED" = "fr $NEW_VERSION" ] || fail "the new binary reports '$REPORTED', expected 'fr $NEW_VERSION'"

mkdir -p "$INSTALL_DIR"
if [ -f "$INSTALL_DIR/fr" ] && [ ! -L "$INSTALL_DIR/fr" ]; then
  OLD="$("$INSTALL_DIR/fr" --version 2>/dev/null || echo 'fr unknown')"
  cp -p "$INSTALL_DIR/fr" "$INSTALL_DIR/fr.previous"
  say "Kept the current binary ($OLD) as $INSTALL_DIR/fr.previous"
fi
cp "$TMP/x/fr" "$INSTALL_DIR/.fr.new.$$"
mv -f "$INSTALL_DIR/.fr.new.$$" "$INSTALL_DIR/fr"
if [ -f "$INSTALL_DIR/fullrepo" ] && [ ! -L "$INSTALL_DIR/fullrepo" ]; then
  mv -f "$INSTALL_DIR/fullrepo" "$INSTALL_DIR/fullrepo.previous"
fi
ln -sf fr "$INSTALL_DIR/fullrepo"

# Where `fr self-update` looks for new releases.
mkdir -p "$HOME/.fullrepo"
chmod 0700 "$HOME/.fullrepo"
printf '{"server":"%s","channel":"%s"}\n' "$SERVER" "$CHANNEL" > "$HOME/.fullrepo/update.json.$$"
mv -f "$HOME/.fullrepo/update.json.$$" "$HOME/.fullrepo/update.json"

say "Installed fr $NEW_VERSION in $INSTALL_DIR (fullrepo is a link to fr)."
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) say "Add $INSTALL_DIR to your PATH, for example: export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
if [ -f "$HOME/.fullrepo-agent/agent.pid" ] && kill -0 "$(cat "$HOME/.fullrepo-agent/agent.pid")" 2>/dev/null; then
  say "The native agent still runs the previous binary: run 'fr agent restart' (running commands continue)."
fi
say "Next: fr login $SERVER"
