#!/usr/bin/env bash
# Build a signed Wingman.app (release), then install to /Applications.
# Wingman works without Pi; --with-pi includes it so it can be switched on in Settings.
# Usage: scripts/bundle-mac.sh [--no-install] [--with-pi]
# Signing identity: $APPLE_SIGN_IDENTITY, else the first "Apple Development" identity in the keychain.
set -euo pipefail
INSTALL=1
PI=()
for a in "$@"; do
  case "$a" in
    --no-install) INSTALL=0 ;;
    --with-pi) PI=(--resource resources/pi:pi) ;;
    *) echo "unknown option: $a"; exit 1 ;;
  esac
done
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

NAME="Wingman"
BUNDLE_ID="com.mrigashira.wingman"
IDENTITY="${APPLE_SIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk -F'"' '/Apple Development/{print $2; exit}')}"
if [ -z "$IDENTITY" ]; then
  IDENTITY="-"
  echo "No Apple Development certificate: signing for this Mac only. macOS will ask for permissions again after each rebuild."
fi

if [ ${#PI[@]} -gt 0 ]; then
  [ -d resources/pi ] || { echo "missing resources/pi — run scripts/fetch-pi.sh"; exit 1; }
  # The app must ship the current extension: it holds the "ask first" check for Pi's commands.
  cp pi/wingman.ts resources/pi/wingman.ts
fi

rune bundle \
  --name "$NAME" --id "$BUNDLE_ID" \
  --mic="Wingman listens so you can ask it to do things on your Mac." \
  --category public.app-category.productivity \
  --icon resources/Wingman.icns \
  ${PI[@]+"${PI[@]}"} \
  --entitlements scripts/wingman.entitlements \
  --sign-identity "$IDENTITY" \
  --format app \
  -o target/bundle

APP="target/bundle/$NAME.app"
[ -d "$APP" ] || APP=$(find target/bundle -maxdepth 3 -name "$NAME.app" | head -1)
echo "built: $APP ($(du -sh "$APP" | cut -f1))"
codesign --verify --deep --strict "$APP" && echo "signature ok"

if [ "$INSTALL" = 1 ]; then
  rm -rf "/Applications/$NAME.app"
  ditto "$APP" "/Applications/$NAME.app"
  echo "installed: /Applications/$NAME.app"
fi
