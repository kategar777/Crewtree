#!/usr/bin/env bash
# Makes dist/multiharness-macos-arm64.dmg.
set -euo pipefail
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
stage=target/dmg
app="$stage/MultiHarness.app"
rm -rf "$stage" target/multiharness.iconset
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" target/multiharness.iconset dist
cp "target/${TARGET:+$TARGET/}release/multiharness" "$app/Contents/MacOS/multiharness"
lipo -info "$app/Contents/MacOS/multiharness"
for size in 16 32 128 256 512; do
  sips -z $size $size packaging/multiharness.png --out target/multiharness.iconset/icon_${size}x${size}.png >/dev/null
done
iconutil -c icns target/multiharness.iconset -o "$app/Contents/Resources/multiharness.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>MultiHarness</string>
  <key>CFBundleIdentifier</key><string>click.kategar.multiharness</string>
  <key>CFBundleExecutable</key><string>multiharness</string>
  <key>CFBundleIconFile</key><string>multiharness</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
# An ad-hoc signature: not a developer certificate, but it keeps the bundle whole.
codesign --force --deep --sign - "$app"
codesign --verify --deep --strict "$app"
ln -s /Applications "$stage/Applications"
hdiutil create -volname MultiHarness -srcfolder "$stage" -ov -format UDZO dist/multiharness-macos-arm64.dmg
hdiutil verify dist/multiharness-macos-arm64.dmg
