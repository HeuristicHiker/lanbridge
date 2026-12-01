#!/usr/bin/env bash
# Turns the two compiled macOS binaries into a universal LanBridge.app inside
# a .dmg, using only tools that ship with macOS.
#
# Usage: bundle-macos.sh <output.dmg>
# Expects target/{aarch64,x86_64}-apple-darwin/release/lanbridge to exist.
#
# Signing: with MACOS_SIGN_P12 (a base64 .p12) and MACOS_SIGN_PASSWORD set,
# the app is signed with that certificate. Without them it gets an ad-hoc
# signature, which is what a build from source or from a fork gets.
set -euo pipefail

out="$1"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
build="${GITHUB_SHA:-dev}"
build="${build:0:7}"
identifier="io.github.heuristichiker.lanbridge"

stage="$(mktemp -d)"
app="$stage/LanBridge.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

# One binary that runs on both Apple silicon and Intel.
lipo -create -output "$app/Contents/MacOS/lanbridge" \
  target/aarch64-apple-darwin/release/lanbridge \
  target/x86_64-apple-darwin/release/lanbridge
chmod 755 "$app/Contents/MacOS/lanbridge"
cp app/src-tauri/icons/icon.icns "$app/Contents/Resources/icon.icns"
sed -e "s/@VERSION@/$version/" -e "s/@BUILD@/$build/" app/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

if [[ -n "${MACOS_SIGN_P12:-}" ]]; then
  # The project's own self-signed certificate. Apple does not vouch for it,
  # so Gatekeeper treats the app exactly as it treats an ad-hoc one. What it
  # changes: every build carries the same signer, so macOS sees an update as
  # the same app and keeps its Accessibility and Input Monitoring grants.
  secrets="$(mktemp -d)"
  keychain="$secrets/sign.keychain-db"
  keychain_password="$(uuidgen)"
  printf '%s' "$MACOS_SIGN_P12" | base64 --decode > "$secrets/sign.p12"
  security create-keychain -p "$keychain_password" "$keychain"
  security set-keychain-settings -lut 900 "$keychain"
  security unlock-keychain -p "$keychain_password" "$keychain"
  security import "$secrets/sign.p12" -k "$keychain" -P "$MACOS_SIGN_PASSWORD" -T /usr/bin/codesign >/dev/null
  rm -f "$secrets/sign.p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" >/dev/null
  # codesign only looks in keychains on the search list.
  # shellcheck disable=SC2046
  security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
  identity="$(security find-identity -p codesigning "$keychain" | awk '$2 ~ /^[0-9A-F]{40}$/ { print $2; exit }')"
  [[ -n "$identity" ]] || { echo "the signing certificate was not found after import" >&2; exit 1; }
  codesign --force --sign "$identity" --keychain "$keychain" --identifier "$identifier" "$app"
  security delete-keychain "$keychain"
  rm -rf "$secrets"
  echo "signed with certificate $identity"
else
  # Ad-hoc signature: nobody's certificate behind it. Apple silicon will not
  # run unsigned code at all, so there has to be one.
  codesign --force --sign - --identifier "$identifier" "$app"
  echo "signed ad hoc"
fi
codesign --verify --deep --strict --verbose=2 "$app"

# The usual drag-to-Applications layout.
ln -s /Applications "$stage/Applications"
rm -f "$out"
hdiutil create -volname "LanBridge" -srcfolder "$stage" -ov -format UDZO "$out"

echo "architectures: $(lipo -archs "$app/Contents/MacOS/lanbridge")"
codesign --display --verbose=2 "$app" 2>&1 | grep -E "Identifier|Signature|Authority|TeamIdentifier" || true
# What macOS will hold an update to before treating it as the same app.
codesign --display --requirements - "$app" 2>/dev/null | grep "designated" || true
rm -rf "$stage"
