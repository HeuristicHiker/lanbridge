#!/usr/bin/env bash
# Turns the two compiled macOS binaries into a universal LanBridge.app inside
# a .dmg, using only tools that ship with macOS.
#
# Usage: bundle-macos.sh <output.dmg>
# Expects target/{aarch64,x86_64}-apple-darwin/release/lanbridge to exist.
set -euo pipefail

out="$1"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
build="${GITHUB_SHA:-dev}"
build="${build:0:7}"

stage="$(mktemp -d)"
app="$stage/LanBridge.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

# One binary that runs on both Apple silicon and Intel.
lipo -create -output "$app/Contents/MacOS/lanbridge" \
  target/aarch64-apple-darwin/release/lanbridge \
  target/x86_64-apple-darwin/release/lanbridge
cp app/src-tauri/icons/icon.icns "$app/Contents/Resources/icon.icns"
sed -e "s/@VERSION@/$version/" -e "s/@BUILD@/$build/" app/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

# Ad-hoc signature: no Apple Developer ID behind it, but Apple silicon will
# not run unsigned code at all, and the privacy permissions are tracked
# against the signed bundle identifier.
codesign --force --sign - --identifier io.github.heuristichiker.lanbridge "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# The usual drag-to-Applications layout.
ln -s /Applications "$stage/Applications"
rm -f "$out"
hdiutil create -volname "LanBridge" -srcfolder "$stage" -ov -format UDZO "$out"

echo "architectures: $(lipo -archs "$app/Contents/MacOS/lanbridge")"
codesign --display --verbose=2 "$app" 2>&1 | grep -E "Identifier|Signature|TeamIdentifier" || true
rm -rf "$stage"
