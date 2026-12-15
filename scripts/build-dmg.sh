#!/usr/bin/env bash
# Packs target/app/rust-table.app (scripts/build-app.sh) into
# target/app/rust-table-<version>.dmg (M5-11): the app and a link to
# /Applications to drag it onto. Prints the image's path and SHA-256.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
app="target/app/rust-table.app"
[ -d "$app" ] || { echo "no $app: run scripts/build-app.sh first" >&2; exit 1; }
version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")"
dmg="target/app/rust-table-$version.dmg"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname "rust-table $version" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg"
hdiutil verify -quiet "$dmg"
shasum -a 256 "$dmg" | tee "$dmg.sha256"
