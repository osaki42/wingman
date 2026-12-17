#!/usr/bin/env bash
# Install a staged Wingman Linux bundle into a user-level prefix (default: ~/.local).
# Usage: ./install.sh [--prefix DIR]
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local}"
while [ $# -gt 0 ]; do
  case "$1" in
    --help|-h)
      cat <<USAGE
Usage: ./install.sh [--prefix DIR]

Installs Wingman from this directory into DIR (default: \$HOME/.local):
  DIR/lib/wingman/          binary, launcher, resources/pi, LICENSE, README.md
  DIR/bin/wingman           launcher on PATH
  DIR/share/applications/wingman.desktop

No system directories are modified unless you pass a system prefix yourself.
USAGE
      exit 0
      ;;
    --prefix)
      [ $# -ge 2 ] || { echo "--prefix needs a directory" >&2; exit 1; }
      PREFIX="$2"
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#--prefix=}"
      shift
      ;;
    *)
      echo "unknown argument: $1 (try --help)" >&2
      exit 1
      ;;
  esac
done

SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ -x "$SRC/wingman-rune" ] || { echo "missing $SRC/wingman-rune" >&2; exit 1; }
[ -f "$SRC/wingman" ] || { echo "missing $SRC/wingman launcher" >&2; exit 1; }

LIB="$PREFIX/lib/wingman"
BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
mkdir -p "$LIB" "$BIN" "$APPS"

install -m 0755 "$SRC/wingman-rune" "$LIB/wingman-rune"
install -m 0755 "$SRC/wingman" "$LIB/wingman"
install -m 0644 "$SRC/LICENSE" "$LIB/LICENSE"
install -m 0644 "$SRC/README.md" "$LIB/README.md"
rm -rf "$LIB/resources"
if [ -d "$SRC/resources/pi" ]; then
  mkdir -p "$LIB/resources"
  cp -R "$SRC/resources/pi" "$LIB/resources/pi"
fi

ln -sfn "../lib/wingman/wingman" "$BIN/wingman"

TARGET="$LIB/wingman"
ESCAPED="$(printf '%s' "$TARGET" | sed 's/[&|\\]/\\&/g')"
sed -e "s|@EXEC@|\"$ESCAPED\"|g" -e "s|@TRYEXEC@|$ESCAPED|g" \
  "$SRC/wingman.desktop.in" > "$APPS/wingman.desktop"
chmod 0644 "$APPS/wingman.desktop"

echo "installed: $BIN/wingman -> $LIB/wingman"
echo "desktop:   $APPS/wingman.desktop"
if [ ! -d "$LIB/resources/pi" ]; then
  echo "note: resources/pi was not bundled; set WINGMAN_PI_DIR or run scripts/fetch-pi.sh" >&2
fi
