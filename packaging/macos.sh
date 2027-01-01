#!/usr/bin/env bash
# Makes dist/crewtree-macos-arm64.dmg.
set -euo pipefail
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
stage=target/dmg
app="$stage/Crewtree.app"
rm -rf "$stage" target/crewtree.iconset
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" target/crewtree.iconset dist
cp "target/${TARGET:+$TARGET/}release/crewtree" "$app/Contents/MacOS/crewtree"
lipo -info "$app/Contents/MacOS/crewtree"
for size in 16 32 128 256 512; do
  sips -z $size $size packaging/crewtree.png --out target/crewtree.iconset/icon_${size}x${size}.png >/dev/null
done
iconutil -c icns target/crewtree.iconset -o "$app/Contents/Resources/crewtree.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Crewtree</string>
  <key>CFBundleIdentifier</key><string>click.kategar.crewtree</string>
  <key>CFBundleExecutable</key><string>crewtree</string>
  <key>CFBundleIconFile</key><string>crewtree</string>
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
hdiutil create -volname Crewtree -srcfolder "$stage" -ov -format UDZO dist/crewtree-macos-arm64.dmg
hdiutil verify dist/crewtree-macos-arm64.dmg
