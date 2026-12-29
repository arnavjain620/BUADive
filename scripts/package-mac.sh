#!/bin/sh
# Build BUA Dive Personal.app, the zip used by the updater and a disk image.
# SIGN_IDENTITY="Developer ID Application: …" signs for distribution. NOTARY_PROFILE names a
# `notarytool store-credentials` profile. Without them the app is signed for this Mac only.
set -eu
cd "$(dirname "$0")/.."
release="${CARGO_TARGET_DIR:-target}/release"
if [ "$(uname -m)" = arm64 ]; then
    cargo build --locked --release -p buadive-app --bin buadive
    binary="$release/buadive"
    version=$("$binary" --version | cut -d' ' -f2)
elif [ "${1:-}" = --cross-arm64 ] && [ "$(uname -s)" = Darwin ]; then
    # Intel hosts can package the app, but cannot launch the arm64 binary to read its version.
    cargo build --locked --release --target aarch64-apple-darwin -p buadive-app --bin buadive
    binary="${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/release/buadive"
    version=$(cargo metadata --locked --format-version 1 --no-deps | python3 -c '
import json,sys
print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "buadive-app"))')
else
    echo "Use an Apple Silicon Mac or pass --cross-arm64 on an Intel Mac with the Rust ARM target." >&2
    exit 1
fi
lipo "$binary" -verify_arch arm64
stage="$release/macos"
app="$stage/BUA Dive Personal.app"
rm -rf "$stage"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$stage/icon.iconset"
cp "$binary" "$app/Contents/MacOS/buadive"

for size in 16 32 128 256 512; do
    sips -z $size $size assets/logo.png --out "$stage/icon.iconset/icon_${size}x${size}.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) assets/logo.png --out "$stage/icon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$stage/icon.iconset" -o "$app/Contents/Resources/buadive.icns"

sed "s/@VERSION@/$version/g" scripts/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# The hardened runtime is required for notarization. The entitlements allow the microphone and
# the voice libraries, which are downloaded after installation.
if [ -n "${SIGN_IDENTITY:-}" ]; then
    codesign --force --timestamp --options runtime --entitlements scripts/entitlements.plist --sign "$SIGN_IDENTITY" "$app"
else
    codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"

zip="$release/BUA-Dive-macOS-arm64.zip"
dmg="$release/BUA-Dive-macOS-arm64.dmg"
rm -f "$zip" "$dmg"
if [ -n "${NOTARY_PROFILE:-}" ]; then
    ditto -c -k --keepParent "$app" "$stage/notarize.zip"
    xcrun notarytool submit "$stage/notarize.zip" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$app"
fi
ditto -c -k --keepParent "$app" "$zip"
mkdir "$stage/dmg"
ditto "$app" "$stage/dmg/BUA Dive Personal.app"
ln -s /Applications "$stage/dmg/Applications"
hdiutil create -quiet -volname "BUA Dive Personal" -srcfolder "$stage/dmg" -format UDZO "$dmg"
shasum -a 256 "$zip" "$dmg"
