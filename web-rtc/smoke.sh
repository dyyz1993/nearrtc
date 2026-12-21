#!/usr/bin/env bash
# WebRTC interoperability smoke test: run web-rtc/interop.html in headless
# Chrome and fail unless ICE/DTLS/SCTP/DataChannel all reach connected.
#
#   bash web-rtc/smoke.sh [extra run-interop.mjs args]
#
# Result JSON path: $NEARTC_INTEROP_JSON (default web-rtc/interop-result.json)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${NEARTC_INTEROP_JSON:-$ROOT/web-rtc/interop-result.json}"

node "$ROOT/web-rtc/run-interop.mjs" --json "$OUT" "$@"

echo "webrtc interop: PASS (result at $OUT)"
