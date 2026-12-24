#!/bin/sh
# Builds target/Whisperer.app.
#
# It is signed with the first code signing identity in the keychain, or the one in
# SIGNING_IDENTITY. macOS ties the microphone and accessibility permissions to the signature, so
# with an ad-hoc one they have to be granted again after every build.
set -eu
cd "$(dirname "$0")/../.."
export MACOSX_DEPLOYMENT_TARGET=15.0

cargo build --release --locked -p whisperer

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
app=target/Whisperer.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp target/release/whisperer "$app/Contents/MacOS/"
sed "s/@VERSION@/$version/" packaging/macos/Info.plist > "$app/Contents/Info.plist"

identity=${SIGNING_IDENTITY:-$(security find-identity -v -p codesigning | awk 'NR == 1 && /"/ { print $2 }')}
if [ -z "$identity" ]; then
    echo "No signing identity found; signing ad hoc." >&2
    identity=-
fi
codesign --force --options runtime --entitlements packaging/macos/entitlements.plist \
    --sign "$identity" "$app"
codesign --verify --strict "$app"
echo "Built $app"
