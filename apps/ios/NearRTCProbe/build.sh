#!/usr/bin/env bash
# Builds the iOS probe app without an Xcode project: the Rust viewer as a
# static library, NearRTCWires as a Swift module, then swiftc against the SDK.
# Needs rustup and Xcode; nothing is signed with a real identity.
#   apps/ios/NearRTCProbe/build.sh [out-dir] [sim|ios]
set -euo pipefail
cd "$(dirname "$0")/../../.."
OUT=${1:-apps/ios/NearRTCProbe/build}
KIND=${2:-sim}
if [ "$KIND" = sim ]; then
  TARGET=aarch64-apple-ios-sim; SDKNAME=iphonesimulator; TRIPLE=arm64-apple-ios17.0-simulator
else
  TARGET=aarch64-apple-ios; SDKNAME=iphoneos; TRIPLE=arm64-apple-ios17.0
fi
export PATH=$HOME/.cargo/bin:$PATH
rustup target list --installed | /usr/bin/grep -qx "$TARGET" || rustup target add "$TARGET"
(cd crates && cargo build --release --target "$TARGET" -p nearrtc-probe)
SDK=$(xcrun --sdk "$SDKNAME" --show-sdk-path)
SWIFT=(-sdk "$SDK" -target "$TRIPLE" -swift-version 5 -O)
rm -rf "$OUT"
mkdir -p "$OUT/modules" "$OUT/NearRTCProbe.app"
swiftc "${SWIFT[@]}" -parse-as-library -module-name NearRTCWires -emit-module \
  -emit-module-path "$OUT/modules/NearRTCWires.swiftmodule" -emit-library -static \
  -o "$OUT/modules/libNearRTCWires.a" apps/macos/Sources/NearRTCWires/Wires.swift
# The static library by path: cargo also leaves a dylib next to it.
swiftc "${SWIFT[@]}" -I "$OUT/modules" -I apps/ios/NearRTCProbe/include -L "$OUT/modules" -lNearRTCWires \
  -framework Metal -framework QuartzCore -framework UIKit -framework VideoToolbox -framework CoreMedia \
  -framework AVFoundation -framework Network -framework CoreImage -framework Security -framework Foundation \
  apps/ios/NearRTCProbe/main.swift apps/ios/NearRTCProbe/TransportBridge.swift apps/ios/NearRTCProbe/FrameView.swift \
  apps/macos/Sources/NearRTCViewer/Decoder.swift apps/macos/Sources/NearRTCViewer/Probe.swift apps/macos/Sources/NearRTCViewer/InputClient.swift \
  "crates/target/$TARGET/release/libnearrtc_probe.a" -o "$OUT/NearRTCProbe.app/NearRTCProbe"
cp apps/ios/NearRTCProbe/Info.plist "$OUT/NearRTCProbe.app/"
codesign -s - --force "$OUT/NearRTCProbe.app" >/dev/null 2>&1 || true
ls -la "$OUT/NearRTCProbe.app"
