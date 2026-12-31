#!/usr/bin/env bash
# Wrap a built NearRTCHost / NearRTCViewer in a minimal .app bundle so macOS can
# grant it Screen Recording and Accessibility: permissions are tied to the app
# bundle LaunchServices starts (`open -a`), not to a bare binary run from ssh.
#
# Usage: make-app-shell.sh <build-dir> <dest-dir> [host|viewer]
#   build-dir  SwiftPM release directory holding the executables
#   dest-dir   where the bundle lands, normally ~/Applications
# The binary is copied, so rebuild + rerun to pick up a new build. Ad-hoc
# signing: a rebuilt bundle is a new identity and has to be granted again.
set -eu
build=${1:?build dir}
dest=${2:?destination dir}
which=${3:-host}
case "$which" in
  host) name=NearRTCHost; identifier=top.lpm1.nearrtc.host ;;
  viewer) name=NearRTCViewer; identifier=top.lpm1.nearrtc.viewer ;;
  *) echo "third argument must be host or viewer" >&2; exit 2 ;;
esac
binary="$build/$name"
[ -x "$binary" ] || { echo "missing $binary" >&2; exit 2; }
app="$dest/$name.app"
mkdir -p "$app/Contents/MacOS"
cp "$binary" "$app/Contents/MacOS/$name"
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>$identifier</string>
  <key>CFBundleName</key><string>$name</string>
  <key>CFBundleExecutable</key><string>$name</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict></plist>
EOF
codesign --force --sign - "$app" 2>&1 | grep -v 'replacing existing signature' || true
echo "$app"
