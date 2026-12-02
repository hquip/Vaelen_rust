#!/usr/bin/env bash
set -euo pipefail

cli="${1:?Usage: package-macos.sh CLI GUI OUTPUT_DIR}"
gui="${2:?Missing GUI executable}"
out="${3:?Missing output directory}"
icon="$(dirname "$0")/../crates/vsm-gui/icons/icon.icns"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

app="$work/VSM.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out"
install -m 755 "$cli" "$app/Contents/MacOS/vsm"
install -m 755 "$gui" "$app/Contents/MacOS/vsm-gui"
cp "$icon" "$app/Contents/Resources/VSM.icns"
codesign --force --sign - "$app/Contents/MacOS/vsm"

version="$("$app/Contents/MacOS/vsm" --version)"
version="${version#vsm v}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$ ]]
numeric_version="${version%%[+-]*}"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>VSM</string>
  <key>CFBundleExecutable</key><string>vsm-gui</string>
  <key>CFBundleIdentifier</key><string>com.hquip.vaelen</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>VSM.icns</string>
  <key>CFBundleShortVersionString</key><string>${numeric_version}</string>
  <key>CFBundleVersion</key><string>${numeric_version}</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
ditto -c -k --keepParent "$app" "$out/vsm-gui-macos-universal.zip"
