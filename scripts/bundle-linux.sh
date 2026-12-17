#!/usr/bin/env bash
# Build a Linux bundle/tarball of Wingman (binary + Pi runtime if present), with a
# user-level install option and a Linux runtime dependency report.
#
# Usage: scripts/bundle-linux.sh [options]
#   --debug             build the debug profile (default: release)
#   --install           install into the user prefix after packaging (~/.local)
#   --no-install        do not install (default)
#   --out DIR           staging/tarball output dir (default: target/bundle-linux)
#   --prefix DIR        install prefix for --install (default: ~/.local)
#   --skip-build        reuse an existing target/<profile>/wingman-rune
#   --check             only print the runtime dependency report
#   -h, --help          show this help
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

NAME="wingman-linux-x86_64"
PROFILE="release"
BUILD=1
INSTALL=0
CHECK_ONLY=0
OUT="$ROOT/target/bundle-linux"
PREFIX="${PREFIX:-$HOME/.local}"

usage() {
  sed -n '2,13p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --help|-h) usage; exit 0 ;;
    --debug) PROFILE="debug"; shift ;;
    --release) PROFILE="release"; shift ;;
    --install) INSTALL=1; shift ;;
    --no-install) INSTALL=0; shift ;;
    --skip-build) BUILD=0; shift ;;
    --check) CHECK_ONLY=1; shift ;;
    --out)
      [ $# -ge 2 ] || { echo "--out needs a directory" >&2; exit 1; }
      OUT="$2"; shift 2 ;;
    --out=*) OUT="${1#--out=}"; shift ;;
    --prefix)
      [ $# -ge 2 ] || { echo "--prefix needs a directory" >&2; exit 1; }
      PREFIX="$2"; shift 2 ;;
    --prefix=*) PREFIX="${1#--prefix=}"; shift ;;
    *) echo "unknown argument: $1 (try --help)" >&2; exit 1 ;;
  esac
done

# ---- runtime dependency report (never installs anything; never fails) -------
report_deps() {
  echo "==> Linux runtime dependencies"
  local missing=0
  for tool in hyprctl grim wtype ydotool ydotoold; do
    if command -v "$tool" >/dev/null 2>&1; then
      printf '  [ok]      %-9s %s\n' "$tool" "$(command -v "$tool")"
    else
      printf '  [missing] %-9s\n' "$tool"
      missing=$((missing + 1))
    fi
  done

  if [ -e /dev/uinput ]; then
    if [ -r /dev/uinput ] && [ -w /dev/uinput ]; then
      echo "  [ok]      /dev/uinput is readable/writable by $(id -un)"
    elif id -nG 2>/dev/null | tr ' ' '\n' | grep -qx input; then
      echo "  [warn]    /dev/uinput exists; user is in input group (re-login may be needed)"
    else
      echo "  [warn]    /dev/uinput exists but is not accessible; add user to input group or add a udev/uaccess rule"
    fi
  else
    echo "  [warn]    /dev/uinput not present; ydotool keyboard shortcuts/Return will not work"
  fi

  local atspi_ok=0
  if [ -n "${AT_SPI_BUS_ADDRESS:-}" ]; then
    atspi_ok=1
  elif command -v busctl >/dev/null 2>&1 && busctl --user status org.a11y.Bus >/dev/null 2>&1; then
    atspi_ok=1
  elif command -v dbus-send >/dev/null 2>&1 && dbus-send --session --dest=org.a11y.Bus --print-reply /org/a11y/bus org.a11y.Bus.GetAddress >/dev/null 2>&1; then
    atspi_ok=1
  fi
  if [ "$atspi_ok" = 1 ]; then
    echo "  [ok]      AT-SPI accessibility bus reachable"
  else
    echo "  [warn]    AT-SPI accessibility bus not detected (optional; screenshots still work)"
  fi
  echo "  note: mouse click/scroll/drag uses zwlr_virtual_pointer_v1 (no ydotool needed)."
  echo "  note: packages are not installed automatically; only missing tools are reported."
  return 0
}

if [ "$CHECK_ONLY" = 1 ]; then
  report_deps
  exit 0
fi

report_deps

# ---- build ------------------------------------------------------------------
if [ "$BUILD" = 1 ]; then
  if [ "$PROFILE" = "release" ]; then
    echo "==> cargo build --release"
    cargo build --release
  else
    echo "==> cargo build (debug)"
    cargo build
  fi
fi

BIN="target/$PROFILE/wingman-rune"
[ -x "$BIN" ] || { echo "missing built binary: $BIN (run without --skip-build)" >&2; exit 1; }

# ---- stage ------------------------------------------------------------------
STAGE="$OUT/$NAME"
echo "==> staging $STAGE"
rm -rf "$STAGE"
mkdir -p "$STAGE/resources" "$STAGE/scripts"

install -m 0755 "$BIN" "$STAGE/wingman-rune"
install -m 0644 LICENSE "$STAGE/LICENSE"
install -m 0644 README.md "$STAGE/README.md"
install -m 0755 packaging/linux/wingman-launcher.sh "$STAGE/wingman"
install -m 0755 packaging/linux/install.sh "$STAGE/install.sh"
install -m 0644 packaging/linux/wingman.desktop.in "$STAGE/wingman.desktop.in"
sed -e 's|@EXEC@|wingman|g' -e 's|@TRYEXEC@|wingman|g' \
  packaging/linux/wingman.desktop.in > "$STAGE/wingman.desktop"
chmod 0644 "$STAGE/wingman.desktop"
install -m 0755 scripts/fetch-pi.sh "$STAGE/scripts/fetch-pi.sh"

PI_OK=1
for f in node dist/cli.js wingman.ts; do
  [ -f "resources/pi/$f" ] || PI_OK=0
done
if [ "$PI_OK" = 1 ]; then
  cp -R resources/pi "$STAGE/resources/pi"
  # Ship the current extension (holds the "ask first" check for Pi's commands).
  if [ -f pi/wingman.ts ]; then
    cp pi/wingman.ts "$STAGE/resources/pi/wingman.ts"
  fi
  echo "    bundled Pi runtime: resources/pi ($(du -sh "$STAGE/resources/pi" | cut -f1))"
else
  if [ -d resources/pi ]; then
    echo "    WARNING: resources/pi is incomplete (need node, dist/cli.js, wingman.ts) — packaging without it." >&2
  else
    echo "    WARNING: resources/pi is missing — packaging without the Pi runtime." >&2
  fi
  echo "             Run scripts/fetch-pi.sh before packaging for a complete bundle;" >&2
  echo "             otherwise set WINGMAN_PI_DIR at runtime." >&2
  rmdir "$STAGE/resources" 2>/dev/null || true
fi

# Never ship logs, secrets, or local state from the repo.
find "$STAGE" \( -name '*.log' -o -name '*.jsonl' -o -name '.env' -o -name '.env.*' \) -delete

# ---- tarball ----------------------------------------------------------------
TARBALL="$OUT/$NAME.tar.gz"
echo "==> packaging $TARBALL"
rm -f "$TARBALL"
tar -C "$OUT" --sort=name --owner=0 --group=0 --numeric-owner -czf "$TARBALL" "$NAME"
echo "built: $TARBALL ($(du -h "$TARBALL" | cut -f1))"

# ---- optional user-level install -------------------------------------------
if [ "$INSTALL" = 1 ]; then
  echo "==> installing into $PREFIX"
  "$STAGE/install.sh" --prefix "$PREFIX"
else
  echo "not installed; staging dir: $STAGE (pass --install to install into $PREFIX)"
fi
