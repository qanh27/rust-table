#!/usr/bin/env bash
# Builds rust-table.app: a universal
# release binary, Info.plist (bundle id, SQLite and DuckDB document types), the icon,
# the licence notices (cargo-about, plus the bundled fonts' and icons'),
# ad-hoc signed. Run from anywhere; writes target/app/rust-table.app.
#
#   scripts/build-app.sh            # universal (arm64 + x86_64)
#   ARCH=native scripts/build-app.sh  # this Mac's architecture only, faster
#
# Needs: rustup targets aarch64-apple-darwin and x86_64-apple-darwin
# (rust-toolchain.toml lists them), cargo-about (`cargo install cargo-about`),
# Xcode's command line tools (lipo, codesign, plutil).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
name="rust-table"
bundle_id="dev.rust-table.app"
version="$(cargo metadata --no-deps --format-version 1 \
  | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="rt-app"))')"
out="target/app"
app="$out/$name.app"

case "${ARCH:-universal}" in
  universal) targets=(aarch64-apple-darwin x86_64-apple-darwin) ;;
  native) targets=("$(rustc -vV | sed -n 's/^host: //p')") ;;
  *) echo "ARCH is universal or native" >&2; exit 2 ;;
esac

for t in "${targets[@]}"; do
  echo "==> cargo build --release --target $t"
  cargo build --release -p rt-app --bin "$name" --target "$t"
done

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
bins=()
for t in "${targets[@]}"; do bins+=("target/$t/release/$name"); done
lipo -create "${bins[@]}" -output "$app/Contents/MacOS/$name"

cp crates/rt-app/assets/icon/rust-table.icns "$app/Contents/Resources/$name.icns"

echo "==> licence notices"
notices="$app/Contents/Resources/licenses.html"
cargo about generate dev/about/licenses.hbs -m crates/rt-app/Cargo.toml -o "$notices"
# Not crates, so not in cargo-about's list: the bundled fonts and the
# Lucide icons gpui-kit-assets carries.
lucide="$(cargo metadata --format-version 1 \
  | python3 -c 'import json,sys,os; print(next(os.path.dirname(p["manifest_path"]) for p in json.load(sys.stdin)["packages"] if p["name"]=="gpui-kit-assets"))')/LICENSE-LUCIDE"
python3 - "$notices" "$lucide" crates/rt-app/assets/fonts/OFL-*.txt <<'PY'
import html, os, sys
notices, files = sys.argv[1], sys.argv[2:]
names = {"LICENSE-LUCIDE": "Lucide icons (ISC)",
         "OFL-RedHatMono.txt": "Red Hat Mono font (OFL-1.1)",
         "OFL-SofiaSansSemiCondensed.txt": "Sofia Sans Semi Condensed font (OFL-1.1)"}
extra = "".join(
    f'<h2>{html.escape(names.get(os.path.basename(f), os.path.basename(f)))}</h2>\n<pre>{html.escape(open(f).read())}</pre>\n'
    for f in files)
page = open(notices).read()
assert "</body>" in page
open(notices, "w").write(page.replace("</body>", extra + "</body>", 1))
PY

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$name</string>
  <key>CFBundleDisplayName</key><string>$name</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleExecutable</key><string>$name</string>
  <key>CFBundleIconFile</key><string>$name</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>Dual-licensed MIT or Apache-2.0.</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>SQLite database</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>CFBundleTypeExtensions</key>
      <array><string>sqlite</string><string>sqlite3</string><string>db</string><string>db3</string><string>s3db</string></array>
      <key>LSItemContentTypes</key>
      <array><string>org.sqlite.sqlite3</string><string>public.database</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>DuckDB database</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>CFBundleTypeExtensions</key>
      <array><string>duckdb</string><string>ddb</string></array>
    </dict>
  </array>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null

echo "==> ad-hoc signing"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict "$app"
echo "built $app ($version, ${targets[*]})"
