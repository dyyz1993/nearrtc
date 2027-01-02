#!/usr/bin/env bash
# Re-signs the CI's device build of the probe with the fixed development
# identity and a development profile that covers the device — the build
# itself stays off this Mac (ios-dev-account.md §2, §7, §8, §11: identity by
# SHA-1, nothing in the keychain is read or changed, no certificate work).
#   apps/ios/NearRTCProbe/sign-device.sh <NearRTCProbe.app> <identity-sha1> <profile.mobileprovision>
# The app's entitlements are the profile's own, with the wildcard
# application-identifier narrowed to the bundle.
set -euo pipefail
APP=${1:?usage: sign-device.sh <NearRTCProbe.app> <identity-sha1> <profile.mobileprovision>}
IDENTITY=${2:?identity sha-1}
PROFILE=${3:?development profile}
PLIST=/usr/libexec/PlistBuddy
security find-identity -v -p codesigning | /usr/bin/grep -q "$IDENTITY" || { echo "identity $IDENTITY is not a usable codesigning identity here" >&2; exit 1; }
INFO=$(security cms -D -i "$PROFILE")
TEAM=$(echo "$INFO" | plutil -extract TeamIdentifier.0 raw -o - -)
APPID=$(echo "$INFO" | plutil -extract Entitlements.application-identifier raw -o - -)
EXPIRES=$(echo "$INFO" | plutil -extract ExpirationDate raw -o - -)
BUNDLE=$("$PLIST" -c 'Print :CFBundleIdentifier' "$APP/Info.plist")
if [ "$APPID" != "$BUNDLE" ]; then
  [ "$APPID" = "${TEAM}.*" ] || { echo "profile covers $APPID, not $BUNDLE" >&2; exit 1; }
fi
[ -x "$APP/NearRTCProbe" ] || chmod +x "$APP/NearRTCProbe"
cp "$PROFILE" "$APP/embedded.mobileprovision"
ENT=$(mktemp /tmp/nearrtc-entitlements.XXXXXX)
trap 'rm -f "$ENT"' EXIT
echo "$INFO" | plutil -extract Entitlements xml1 -o "$ENT" -
"$PLIST" -c "Set :application-identifier ${TEAM}.${BUNDLE}" "$ENT" >/dev/null
if ! "$PLIST" -c 'Print :com.apple.developer.team-identifier' "$ENT" >/dev/null 2>&1; then
  "$PLIST" -c "Add :com.apple.developer.team-identifier string ${TEAM}" "$ENT" >/dev/null
fi
codesign --force --sign "$IDENTITY" --entitlements "$ENT" --timestamp=none "$APP"
codesign --verify --deep --strict "$APP"
echo "signed $BUNDLE with team $TEAM; profile expires $EXPIRES"
codesign -d --entitlements :- "$APP" 2>/dev/null | /usr/bin/grep -E 'application-identifier|get-task-allow' || true
codesign -dvv "$APP" 2>&1 | /usr/bin/grep -E '^Identifier=|^TeamIdentifier=|^Authority=Apple Development' | head -3
