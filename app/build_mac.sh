#!/usr/bin/env bash
# Builds, signs, notarizes and packages AI Shredder for macOS.
#
#   ./app/build_mac.sh                  # signed, notarized app and DMG in app/dist
#   ./app/build_mac.sh --no-notarize    # signed only, for a quick local try
#
# The app runs on both Apple silicon and Intel Macs. Needs Rust with both
# targets (rustup target add aarch64-apple-darwin x86_64-apple-darwin), node
# (for the Tauri command line) and app/mac_release.env.
set -euo pipefail
cd "$(dirname "$0")"

NOTARIZE=1
case "${1:-}" in
  "") ;;
  --no-notarize) NOTARIZE=0 ;;
  *) sed -n '2,9p' "$0"; exit 1 ;;
esac

[[ -f mac_release.env ]] || { echo "ERROR: copy mac_release.env.example to app/mac_release.env first" >&2; exit 1; }
# shellcheck disable=SC1091
source mac_release.env
: "${CODE_SIGN_IDENTITY:?}" "${TEAM_ID:?}"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' src-tauri/Cargo.toml | head -1)"
APP="src-tauri/target/universal-apple-darwin/release/bundle/macos/AI Shredder.app"
DMG="dist/AI-Shredder-$VERSION-universal.dmg"

notarize() {
  : "${ASC_KEY_ID:?}" "${ASC_ISSUER_ID:?}"
  xcrun notarytool submit "$1" --wait --key "$HOME/.appstoreconnect/private_keys/AuthKey_$ASC_KEY_ID.p8" \
    --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID"
}

echo "=== Building and signing $VERSION ==="
# Tauri signs with the hardened runtime and a timestamp.
APPLE_SIGNING_IDENTITY="$CODE_SIGN_IDENTITY" npx --yes @tauri-apps/cli@2 build --bundles app --target universal-apple-darwin
[[ "$(lipo -archs "$APP/Contents/MacOS/ai-shredder")" == "x86_64 arm64" ]] || { echo "ERROR: the app is not built for both kinds of Mac" >&2; exit 1; }
codesign --verify --deep --strict --verbose=2 "$APP"
SIGNED_BY="$(codesign -dv --verbose=4 "$APP" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
[[ "$SIGNED_BY" == "$TEAM_ID" ]] || { echo "ERROR: signed by team '$SIGNED_BY', not $TEAM_ID" >&2; exit 1; }

WORK="$(mktemp -d)"
mkdir -p dist
if [[ "$NOTARIZE" -eq 1 ]]; then
  echo "=== Notarizing the app ==="
  ditto -c -k --keepParent "$APP" "$WORK/app.zip"
  notarize "$WORK/app.zip"
  xcrun stapler staple "$APP"
fi

echo "=== Packaging $DMG ==="
mkdir "$WORK/dmg"
ditto "$APP" "$WORK/dmg/AI Shredder.app"
ln -s /Applications "$WORK/dmg/Applications"
hdiutil create -volname "AI Shredder" -srcfolder "$WORK/dmg" -ov -format UDZO "$DMG" >/dev/null
codesign --force --timestamp --sign "$CODE_SIGN_IDENTITY" "$DMG"
if [[ "$NOTARIZE" -eq 1 ]]; then
  echo "=== Notarizing the DMG ==="
  notarize "$DMG"
  xcrun stapler staple "$DMG"
  spctl --assess --type execute --verbose=2 "$APP"
fi
echo "Done: app/$DMG"
