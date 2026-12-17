#!/usr/bin/env bash
# Download the pinned Node LTS runtime and the Pi coding agent into resources/pi/.
#
# Output layout (resolved by crates/brain/src/bundle.rs):
#   resources/pi/node | node.exe
#   resources/pi/dist/cli.js
#   resources/pi/node_modules/...      (Pi's runtime dependencies)
#   resources/pi/wingman.ts            (copied from pi/wingman.ts)
#   resources/pi/manifest.json         (versions + sha256 of every installed file)
#   resources/pi/.gitignore            (ignores the big binaries; manifest.json stays trackable)
#
# Pinned versions can be overridden with NODE_VERSION / PI_VERSION.
set -euo pipefail

NODE_VERSION="${NODE_VERSION:-v24.8.0}"
PI_VERSION="${PI_VERSION:-1.9.1}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${PI_DEST:-$ROOT/resources/pi}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

sha256() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    sha256sum "$1" | awk '{print $1}'
  fi
}

# ---- detect target ----------------------------------------------------------
uname_s="$(uname -s)"
uname_m="$(uname -m)"
case "$uname_s" in
  Darwin) os="darwin" ;;
  Linux) os="linux" ;;
  MINGW*|MSYS*|CYGWIN*) os="win" ;;
  *) echo "unsupported OS: $uname_s" >&2; exit 1 ;;
esac
case "$uname_m" in
  arm64|aarch64) arch="arm64" ;;
  x86_64|amd64) arch="x64" ;;
  *) echo "unsupported arch: $uname_m" >&2; exit 1 ;;
esac

node_dist="node-${NODE_VERSION}-${os}-${arch}"
if [ "$os" = "win" ]; then
  node_archive="${node_dist}.zip"
else
  node_archive="${node_dist}.tar.gz"
fi
node_url="https://nodejs.org/dist/${NODE_VERSION}/${node_archive}"

mkdir -p "$DEST"

# ---- Node runtime -----------------------------------------------------------
echo "==> Node ${NODE_VERSION} (${os}-${arch})"
curl -fsSL "$node_url" -o "$WORK/$node_archive"
curl -fsSL "https://nodejs.org/dist/${NODE_VERSION}/SHASUMS256.txt" -o "$WORK/SHASUMS256.txt"
expected="$(awk -v f="$node_archive" '$2 == f {print $1}' "$WORK/SHASUMS256.txt")"
[ -n "$expected" ] || { echo "no checksum listed for $node_archive" >&2; exit 1; }
node_sha="$(sha256 "$WORK/$node_archive")"
[ "$expected" = "$node_sha" ] || { echo "checksum mismatch for $node_archive" >&2; exit 1; }

if [ "$os" = "win" ]; then
  unzip -q "$WORK/$node_archive" -d "$WORK/node"
else
  mkdir -p "$WORK/node"
  tar -xzf "$WORK/$node_archive" -C "$WORK/node"
fi
node_root="$WORK/node/$node_dist"
if [ -f "$node_root/node.exe" ]; then
  cp "$node_root/node.exe" "$DEST/node.exe"
  node_bin="$node_root/node.exe"
  npm_cli="$node_root/node_modules/npm/bin/npm-cli.js"
else
  cp "$node_root/bin/node" "$DEST/node"
  chmod +x "$DEST/node"
  node_bin="$node_root/bin/node"
  npm_cli="$node_root/lib/node_modules/npm/bin/npm-cli.js"
fi
[ -f "$npm_cli" ] || { echo "bundled npm not found in Node archive: $npm_cli" >&2; exit 1; }
# Use the downloaded Node's bundled npm so the script does not require a host npm.
export PATH="$(dirname "$node_bin"):$PATH"
npm() { "$node_bin" "$npm_cli" "$@"; }

# ---- Pi CLI (package + runtime deps) ----------------------------------------
echo "==> Pi ${PI_VERSION}"
mkdir -p "$WORK/pi"
(cd "$WORK/pi" && npm pack "@earendil-works/pi-coding-agent@${PI_VERSION}" --silent >/dev/null)
tgz="$(find "$WORK/pi" -maxdepth 1 -name '*.tgz' | head -1)"
[ -n "$tgz" ] || { echo "npm pack produced no tarball" >&2; exit 1; }
tar -xzf "$tgz" -C "$WORK/pi"
# Pi's tarball does not bundle its dependencies; install them for the target runtime.
(cd "$WORK/pi/package" && npm install --omit=dev --no-audit --no-fund --ignore-scripts --silent)

rm -rf "$DEST/dist" "$DEST/node_modules"
cp -R "$WORK/pi/package/dist" "$DEST/dist"
cp -R "$WORK/pi/package/node_modules" "$DEST/node_modules"
cp "$WORK/pi/package/package.json" "$DEST/package.json"
cp "$ROOT/pi/wingman.ts" "$DEST/wingman.ts"

# ---- manifest.json ----------------------------------------------------------
MANIFEST="$DEST/manifest.json"
{
  printf '{\n'
  printf '  "node": "%s",\n' "$NODE_VERSION"
  printf '  "pi": "%s",\n' "$PI_VERSION"
  printf '  "platform": "%s-%s",\n' "$os" "$arch"
  printf '  "node_archive_sha256": "%s",\n' "$node_sha"
  printf '  "files": {\n'
  (cd "$DEST" && find . -type f ! -name manifest.json ! -name .gitignore | LC_ALL=C sort |
    while IFS= read -r f; do printf '    "%s": "%s",\n' "${f#./}" "$(sha256 "$DEST/${f#./}")"; done) | sed '$ s/,$//'
  printf '  }\n}\n'
} > "$MANIFEST"

printf '*\n!.gitignore\n!manifest.json\n' > "$DEST/.gitignore"

echo "==> Pi runtime ready in $DEST (manifest: $MANIFEST)"
