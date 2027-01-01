#!/usr/bin/env bash
# Makes dist/multiharness-linux-amd64.deb and dist/multiharness-linux-x86_64.AppImage.
set -euo pipefail
version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
mkdir -p dist

tree() {
  install -Dm755 target/release/multiharness "$1/usr/bin/multiharness"
  install -Dm644 packaging/multiharness.desktop "$1/usr/share/applications/multiharness.desktop"
  install -Dm644 packaging/multiharness.png "$1/usr/share/icons/hicolor/512x512/apps/multiharness.png"
}

deb=target/deb
rm -rf "$deb" && tree "$deb"
install -Dm644 LICENSE "$deb/usr/share/doc/multiharness/copyright"
mkdir -p "$deb/DEBIAN"
cat > "$deb/DEBIAN/control" <<CONTROL
Package: multiharness
Version: $version
Architecture: amd64
Maintainer: kategar777 <368777327+kategar777@users.noreply.github.com>
Depends: libc6, libfontconfig1, libfreetype6, libvulkan1, libwayland-client0, libx11-xcb1, libxcb1, libxkbcommon0, libxkbcommon-x11-0
Recommends: git, mesa-vulkan-drivers
Section: devel
Priority: optional
Description: A window for Claude Code
CONTROL
dpkg-deb --root-owner-group --build "$deb" dist/multiharness-linux-amd64.deb

app=target/MultiHarness.AppDir
rm -rf "$app" && tree "$app"
cp packaging/multiharness.desktop packaging/multiharness.png "$app/"
ln -s usr/bin/multiharness "$app/AppRun"
curl -fsSL -o target/appimagetool https://github.com/AppImage/appimagetool/releases/download/1.9.0/appimagetool-x86_64.AppImage
chmod +x target/appimagetool
ARCH=x86_64 target/appimagetool --appimage-extract-and-run "$app" dist/multiharness-linux-x86_64.AppImage
