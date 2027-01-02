#!/usr/bin/env bash
# Builds the debug APK without Gradle: cargo (JNI library) → javac → d8 → aapt2
# → zipalign → apksigner. Needs a JDK, an Android SDK (build-tools, one platform)
# and an NDK; nothing is installed outside SDK/NDK directories.
#   SDK=/path/to/Sdk NDK=/path/to/Sdk/ndk/<ver> apps/android/build.sh [out-dir]
set -euo pipefail
cd "$(dirname "$0")/../.."
SDK=${SDK:-$HOME/Android/Sdk}
NDK=${NDK:-$(ls -d "$SDK"/ndk/* | tail -1)}
BUILD_TOOLS=${BUILD_TOOLS:-$(ls -d "$SDK"/build-tools/* | tail -1)}
PLATFORM=${PLATFORM:-$(ls -d "$SDK"/platforms/android-* | sort -V | tail -1)}
OUT=${1:-apps/android/build}
TOOLCHAIN=$(ls -d "$NDK"/toolchains/llvm/prebuilt/* | tail -1)/bin
CLANG=$TOOLCHAIN/aarch64-linux-android24-clang
API=${API:-24}
export PATH=$HOME/.cargo/bin:$PATH

# LIB=<libnearrtc_probe.so> skips cargo: when only Java changed, point it at
# the library from the previous build and the whole thing takes seconds.
if [ -z "${LIB:-}" ]; then
  export CC_aarch64_linux_android=$CLANG
  export AR_aarch64_linux_android=$TOOLCHAIN/llvm-ar
  export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CLANG
  (cd crates && cargo build --release --target aarch64-linux-android --features android -p nearrtc-probe)
  LIB=crates/target/aarch64-linux-android/release/libnearrtc_probe.so
fi
rm -rf "$OUT"
mkdir -p "$OUT/classes/nearrtc/probe" "$OUT/dex" "$OUT/lib/arm64-v8a"
javac --release 11 -classpath "$PLATFORM/android.jar" -d "$OUT/classes" apps/android/src/nearrtc/probe/*.java
"$BUILD_TOOLS/d8" --release --min-api "$API" --lib "$PLATFORM/android.jar" --output "$OUT/dex" "$OUT"/classes/nearrtc/probe/*.class
"$BUILD_TOOLS/aapt2" link -o "$OUT/unsigned.apk" --manifest apps/android/AndroidManifest.xml -I "$PLATFORM/android.jar" \
  --min-sdk-version "$API" --target-sdk-version 34 --version-code 1 --version-name 0.1
(cd "$OUT/dex" && zip -q -X ../unsigned.apk classes.dex)
cp "$LIB" "$OUT/lib/arm64-v8a/"
(cd "$OUT" && zip -q -X unsigned.apk lib/arm64-v8a/libnearrtc_probe.so)
"$BUILD_TOOLS/zipalign" -f -p 4 "$OUT/unsigned.apk" "$OUT/aligned.apk"
KEYSTORE=${KEYSTORE:-apps/android/debug.keystore}
if [ ! -f "$KEYSTORE" ]; then
  keytool -genkeypair -keystore "$KEYSTORE" -alias androiddebugkey -dname "CN=Android Debug,O=Android,C=US" \
    -storepass android -keypass android -keyalg RSA -keysize 2048 -validity 10000 >/dev/null 2>&1
  echo "generated $KEYSTORE"
fi
"$BUILD_TOOLS/apksigner" sign --ks "$KEYSTORE" --ks-pass pass:android --key-pass pass:android \
  --out "$OUT/nearrtc-probe-debug.apk" "$OUT/aligned.apk"
"$BUILD_TOOLS/apksigner" verify --print-certs "$OUT/nearrtc-probe-debug.apk" | head -2
ls -la "$OUT/nearrtc-probe-debug.apk"
