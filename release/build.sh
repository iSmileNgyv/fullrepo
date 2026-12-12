#!/usr/bin/env bash
# Builds a FullRepo release into dist/<version>/: CLI archives (fr, with the native agent on macOS and
# Linux), the VS Code extension, manifest.json and SHA256SUMS. Nothing is uploaded; publish with
#   cli/target/release/fullrepo-release publish dist/<version> --server <url> --repository <key>
#
# Usage: release/build.sh <version> [--channel stable|beta] [--notes FILE] [--targets "<os>-<arch> ..."]
#                         [--cli] [--vscode] [--allow-dirty] [--clean]
#   <version>  semantic version; its X.Y.Z must equal the workspace version in cli/Cargo.toml
#              (a pre-release such as 0.3.0-beta.1 is published on the beta channel)
#   --targets  default: every platform this machine can build (see below)
#   --cli / --vscode  build only that part (default: both)
#   --clean    remove each platform's cargo output (cli/target/<triple>) once it is packaged:
#              about 1-2 GB per platform instead of all of them at once
#
# Toolchain (macOS build host): rustup targets aarch64-apple-darwin, x86_64-apple-darwin,
# aarch64-unknown-linux-gnu, x86_64-unknown-linux-gnu, x86_64-pc-windows-gnu; cargo-zigbuild with zig
# (Linux, glibc 2.17 baseline, libdbus compiled in); mingw-w64 (Windows); Node.js 20+ (extension).
# A Linux host builds its own platform with plain cargo.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${1:-}"
[[ -n "$VERSION" && "$VERSION" != --* ]] || { sed -n '2,19p' "$0"; exit 2; }
shift
CHANNEL=""
NOTES=""
TARGETS=""
WANT_CLI=0
WANT_VSCODE=0
ALLOW_DIRTY=0
CLEAN=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --channel) CHANNEL="$2"; shift 2 ;;
    --notes) NOTES="$2"; shift 2 ;;
    --targets) TARGETS="$2"; shift 2 ;;
    --cli) WANT_CLI=1; shift ;;
    --vscode) WANT_VSCODE=1; shift ;;
    --allow-dirty) ALLOW_DIRTY=1; shift ;;
    --clean) CLEAN=1; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
# Relative to where the script was started, before it changes directory.
if [[ -n "$NOTES" ]]; then
  [[ -f "$NOTES" ]] || { echo "notes file $NOTES not found" >&2; exit 2; }
  NOTES="$(cd "$(dirname "$NOTES")" && pwd)/$(basename "$NOTES")"
fi
if [[ $WANT_CLI == 0 && $WANT_VSCODE == 0 ]]; then WANT_CLI=1; WANT_VSCODE=1; fi
if [[ -z "$CHANNEL" ]]; then
  if [[ "$VERSION" == *-* ]]; then CHANNEL=beta; else CHANNEL=stable; fi
fi

WORKSPACE_VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$ROOT/cli/Cargo.toml")"
[[ "${VERSION%%-*}" == "$WORKSPACE_VERSION" ]] || {
  echo "version $VERSION does not match the workspace version $WORKSPACE_VERSION (cli/Cargo.toml)" >&2; exit 1; }

COMMIT="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
if [[ $ALLOW_DIRTY == 0 ]] && [[ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]]; then
  echo "the work tree has uncommitted changes; commit them or pass --allow-dirty" >&2; exit 1
fi
[[ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]] && COMMIT="$COMMIT-dirty"

DIST="$ROOT/dist/$VERSION"
mkdir -p "$DIST"
export FULLREPO_BUILD_VERSION="$VERSION" FULLREPO_BUILD_COMMIT="$COMMIT" CARGO_INCREMENTAL=0
cd "$ROOT/cli"

HOST_OS="$(uname -s)"
HOST_ARCH="$(uname -m)"
if [[ -z "$TARGETS" ]]; then
  case "$HOST_OS" in
    Darwin) TARGETS="macos-arm64 macos-x86_64 linux-arm64 linux-x86_64 windows-x86_64" ;;
    Linux) TARGETS="linux-$([[ "$HOST_ARCH" == aarch64 ]] && echo arm64 || echo x86_64)" ;;
    *) echo "unsupported build host $HOST_OS" >&2; exit 1 ;;
  esac
fi

triple() {
  case "$1" in
    macos-arm64) echo aarch64-apple-darwin ;;
    macos-x86_64) echo x86_64-apple-darwin ;;
    linux-arm64) echo aarch64-unknown-linux-gnu ;;
    linux-x86_64) echo x86_64-unknown-linux-gnu ;;
    windows-x86_64) echo x86_64-pc-windows-gnu ;;
    *) echo "unknown target $1" >&2; return 1 ;;
  esac
}

# Runs on this machine (for the --version check).
native() {
  case "$HOST_OS-$1" in
    Darwin-macos-arm64) [[ "$HOST_ARCH" == arm64 ]] ;;
    Darwin-macos-x86_64) [[ "$HOST_ARCH" == x86_64 ]] || /usr/bin/arch -x86_64 /usr/bin/true 2>/dev/null ;;
    Linux-linux-x86_64) [[ "$HOST_ARCH" == x86_64 ]] ;;
    Linux-linux-arm64) [[ "$HOST_ARCH" == aarch64 ]] ;;
    *) return 1 ;;
  esac
}

build_cli() {
  local platform="$1" target exe built archive staging
  target="$(triple "$platform")"
  exe=fr; [[ "$platform" == windows-* ]] && exe=fr.exe
  echo "== fr $VERSION for $platform ($target)"
  case "$HOST_OS-$platform" in
    Darwin-linux-*)
      # glibc 2.17 symbols (Ubuntu 14.04+, RHEL 7+); libdbus is compiled in (keyring/vendored).
      cargo zigbuild --release --locked -p fullrepo-cli --bin fr --features vendored --target "$target.2.17"
      ;;
    Linux-linux-*)
      cargo build --release --locked -p fullrepo-cli --bin fr --features vendored --target "$target"
      ;;
    *)
      cargo build --release --locked -p fullrepo-cli --bin fr --target "$target"
      ;;
  esac
  built="target/$target/release/$exe"
  [[ -f "$built" ]] || { echo "missing $built" >&2; return 1; }
  if native "$platform"; then
    local reported
    reported="$("$built" --version)"
    [[ "$reported" == "fr $VERSION" ]] || { echo "$built reports '$reported', expected 'fr $VERSION'" >&2; return 1; }
    echo "   $built --version: $reported"
  fi
  staging="$(mktemp -d)"
  cp "$built" "$staging/$exe"
  chmod 0755 "$staging/$exe"
  archive="$DIST/fr-$VERSION-$platform.tar.gz"
  # Only the binary, no macOS metadata entries, owned by root:root.
  COPYFILE_DISABLE=1 tar -czf "$archive" -C "$staging" --uid 0 --gid 0 "$exe" 2>/dev/null \
    || COPYFILE_DISABLE=1 tar -czf "$archive" -C "$staging" --owner 0 --group 0 "$exe"
  rm -rf "$staging"
  echo "   $(basename "$archive"): $(wc -c < "$archive" | tr -d ' ') bytes"
  if [[ $CLEAN == 1 ]]; then rm -rf "target/$target"; fi
}

MINIMUM_CLI_ARGS=()
if [[ $WANT_VSCODE == 1 ]]; then
  echo "== VS Code extension"
  EXT_VERSION="$(node -p "require('$ROOT/vscode/package.json').version")"
  MINIMUM_CLI="$(node -p "(require('$ROOT/vscode/package.json').fullrepo || {}).minimumCliVersion || ''")"
  (cd "$ROOT/vscode" && npm ci --no-audit --no-fund && npm test && \
    npx --no-install vsce package --allow-missing-repository --out "$DIST/fullrepo-vscode-$EXT_VERSION.vsix")
  [[ -n "$MINIMUM_CLI" ]] && MINIMUM_CLI_ARGS=(--minimum-cli "$MINIMUM_CLI")
fi

if [[ $WANT_CLI == 1 ]]; then
  for platform in $TARGETS; do build_cli "$platform"; done
fi

echo "== manifest"
cargo build --release --locked -p fullrepo-release
NOTES_ARGS=()
[[ -n "$NOTES" ]] && NOTES_ARGS=(--notes "$NOTES")
target/release/fullrepo-release manifest "$DIST" --version "$VERSION" --channel "$CHANNEL" --commit "$COMMIT" \
  ${NOTES_ARGS[@]+"${NOTES_ARGS[@]}"} ${MINIMUM_CLI_ARGS[@]+"${MINIMUM_CLI_ARGS[@]}"}
target/release/fullrepo-release verify "$DIST"
echo
cat "$DIST/SHA256SUMS"
