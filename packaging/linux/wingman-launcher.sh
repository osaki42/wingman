#!/usr/bin/env bash
# Launch Wingman from a staged or installed Linux bundle.
set -euo pipefail
SELF="$(readlink -f "${BASH_SOURCE[0]}")"
DIR="$(cd "$(dirname "$SELF")" && pwd)"
if [ -d "$DIR/resources/pi" ]; then
  export WINGMAN_PI_DIR="${WINGMAN_PI_DIR:-$DIR/resources/pi}"
fi
exec "$DIR/wingman-rune" "$@"
