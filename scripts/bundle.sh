#!/bin/sh
# Build Mantis.app from the release binary. Usage: scripts/bundle.sh [output dir]
set -eu
cd "$(dirname "$0")/.."
OUT="${1:-target}"
cargo build --release -p mantis-app
APP="$OUT/Mantis.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/mantis "$APP/Contents/MacOS/mantis"
# The icon is made from the brand kit's tile by scripts/make-icon.sh.
cp assets/Mantis.icns "$APP/Contents/Resources/Mantis.icns"
VERSION=$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"name":"mantis-app","version":"\([^"]*\)".*/\1/p')
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Mantis</string>
  <key>CFBundleDisplayName</key><string>Mantis</string>
  <key>CFBundleIdentifier</key><string>com.growlyx.mantis</string>
  <key>CFBundleExecutable</key><string>mantis</string>
  <key>CFBundleIconFile</key><string>Mantis</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION:-0.1.0}</string>
  <key>CFBundleVersion</key><string>${VERSION:-0.1.0}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
codesign --force --sign - "$APP" >/dev/null 2>&1 || true
echo "$APP"
