#!/usr/bin/env bash
# Build the macOS (app, DMG, ZIP) or Linux (DEB, tar.gz) packages from a staged payload.
set -euo pipefail
payload=$(cd "$1" && pwd)
out=$2
version=$3
mkdir -p "$out"
out=$(cd "$out" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
docs=(LICENSE README.md SAFETY.md CHANGELOG.md THIRD_PARTY_NOTICES.md third-party-licenses bindings examples 99-kohdalab-anneal.rules)
case "$(uname -s):$(uname -m)" in
  Darwin:arm64)
    name="kohdalab-anneal-$version-macos-arm64"
    app="$scratch/KohdaLab Anneal.app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    install -m 755 "$payload/kohdalab-anneal" "$app/Contents/MacOS/kohdalab-anneal"
    install -m 755 "$payload/kohdalab-anneal-cli" "$app/Contents/MacOS/kohdalab-anneal-cli"
    for file in "${docs[@]}"; do cp -R "$payload/$file" "$app/Contents/Resources/"; done
    iconset="$scratch/icon.iconset"
    mkdir "$iconset"
    for size in 16 32 128 256 512; do
      sips -z $size $size "$payload/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
      double=$((size * 2))
      if [ $double -le 512 ]; then
        sips -z $double $double "$payload/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
      fi
    done
    iconutil -c icns "$iconset" -o "$app/Contents/Resources/icon.icns"
    cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.kohdalab.anneal</string>
<key>CFBundleName</key><string>KohdaLab Anneal</string>
<key>CFBundleDisplayName</key><string>KohdaLab Anneal</string>
<key>CFBundleExecutable</key><string>kohdalab-anneal</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
    plutil -lint "$app/Contents/Info.plist"
    codesign --force --sign - "$app/Contents/MacOS/kohdalab-anneal-cli"
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"
    ditto -c -k --keepParent "$app" "$out/$name-portable.zip"
    ln -s /Applications "$scratch/Applications"
    rm -rf "$iconset"
    hdiutil create -fs HFS+ -format UDZO -volname "KohdaLab Anneal" -srcfolder "$scratch" "$out/$name.dmg"
    ;;
  Linux:x86_64)
    name="kohdalab-anneal-$version-linux-x64"
    mkdir "$scratch/$name"
    cp -R "$payload/." "$scratch/$name/"
    tar -C "$scratch" -czf "$out/$name-portable.tar.gz" "$name"
    pkg="$scratch/deb"
    doc="$pkg/usr/share/doc/kohdalab-anneal"
    mkdir -p "$pkg/DEBIAN" "$pkg/usr/bin" "$doc" "$pkg/usr/share/applications" \
      "$pkg/usr/share/icons/hicolor/512x512/apps" "$pkg/usr/lib/udev/rules.d"
    install -m 755 "$payload/kohdalab-anneal" "$pkg/usr/bin/kohdalab-anneal"
    install -m 755 "$payload/kohdalab-anneal-cli" "$pkg/usr/bin/kohdalab-anneal-cli"
    install -m 644 "$payload/icon.png" "$pkg/usr/share/icons/hicolor/512x512/apps/kohdalab-anneal.png"
    install -m 644 "$payload/99-kohdalab-anneal.rules" "$pkg/usr/lib/udev/rules.d/99-kohdalab-anneal.rules"
    for file in "${docs[@]}"; do cp -R "$payload/$file" "$doc/"; done
    cat >"$pkg/DEBIAN/control" <<CONTROL
Package: kohdalab-anneal
Version: $version
Architecture: amd64
Maintainer: KohdaLab
Section: science
Priority: optional
Depends: libc6 (>= 2.35), libgcc-s1, libgl1, libx11-6, libxkbcommon0, libxkbcommon-x11-0, libegl1, libgl1-mesa-dri, libwayland-client0
Recommends: xdg-desktop-portal
Description: KohdaLab Anneal controller for the ULVAC-RIKO MILA-5000 lamp furnace
 Desktop controller and temperature logger for the MILA-5000 (OMRON E5AR-T)
 over the rear USB port, with a built-in simulator. Installs a udev rule so
 the logged-in user can open the furnace bridge without sudo.
CONTROL
    cat >"$pkg/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if command -v udevadm >/dev/null 2>&1; then
  udevadm control --reload-rules || true
  udevadm trigger --subsystem-match=usb --attr-match=idVendor=0590 || true
fi
POSTINST
    chmod 755 "$pkg/DEBIAN/postinst"
    cat >"$pkg/usr/share/applications/kohdalab-anneal.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=KohdaLab Anneal
Comment=MILA-5000 lamp furnace control and logging
Exec=kohdalab-anneal
Icon=kohdalab-anneal
Terminal=false
Categories=Science;
StartupWMClass=kohdalab-anneal
DESKTOP
    dpkg-deb --root-owner-group --build "$pkg" "$out/$name.deb"
    ;;
  *) echo "Unsupported package host" >&2; exit 1 ;;
esac
