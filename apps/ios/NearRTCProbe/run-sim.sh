#!/usr/bin/env bash
# Runs the iOS probe viewer on a simulator against a synthetic host on this
# Mac: directory and host on this machine, the app in the simulator (its
# network is this machine's), a recording and the app's log collected under
# OUT. Needs apps/ios/NearRTCProbe/build.sh run first and a built NearRTCHost
# in OUT/bin. The pairing key stays in files.
#   OUT=<dir> [SECONDS=40] [UDID=<simulator>] apps/ios/NearRTCProbe/run-sim.sh
set -euo pipefail
cd "$(dirname "$0")/../../.."
OUT=${OUT:?OUT=<dir>}
SECONDS=${SECONDS:-40}
PY=${PY:-}
for candidate in python3.14 python3.13 python3.12 python3.11; do
  if [ -z "$PY" ] && command -v "$candidate" >/dev/null; then PY=$(command -v "$candidate"); fi
done
[ -n "$PY" ] || { echo "no Python 3.11+ found"; exit 2; }
if [ ! -x "$OUT/venv/bin/python" ]; then "$PY" -m venv "$OUT/venv"; fi
"$OUT/venv/bin/python" -c 'import cryptography' 2>/dev/null || "$OUT/venv/bin/python" -m pip install -q cryptography
PY="$OUT/venv/bin/python"
IP=$(ipconfig getifaddr en0)
[ -s "$OUT/pair.key" ] || (umask 077; openssl rand -hex 32 > "$OUT/pair.key")
BUNDLE=apps/ios/NearRTCProbe/build/NearRTCProbe.app
if [ -z "${UDID:-}" ]; then
  UDID=$(xcrun simctl list devices available | /usr/bin/grep -m1 -E "iPhone" | /usr/bin/grep -oE "[0-9A-F-]{36}" | head -1)
fi
echo "udid=$UDID ip=$IP python=$PY"
xcrun simctl bootstatus "$UDID" -b >/dev/null
xcrun simctl install "$UDID" "$BUNDLE"
DATA=$(xcrun simctl get_app_container "$UDID" org.nearrtc.probe data)
mkdir -p "$DATA/Documents"
rm -f "$DATA/Documents/probe.log"
/usr/bin/python3 - "$DATA/Documents/probe.json" "$OUT/pair.key" "$IP" "$SECONDS" <<'PY'
import json, sys
path, key, ip, seconds = sys.argv[1:]
config = {"directory": f"{ip}:45780", "local": "0.0.0.0:45781", "key": open(key).read().strip(),
          "input": f"{ip}:45790", "probe": 0.7, "runSeconds": float(seconds), "logFile": "probe.log"}
json.dump(config, open(path, "w"))
PY
export NEARRTC_PAIR_KEY=$(cat "$OUT/pair.key")
"$PY" -B network-lab/video/resumption.py directory "$IP:45780" > "$OUT/directory.log" 2>&1 &
DIRECTORY=$!
sleep 0.5
"$OUT/bin/NearRTCHost" --directory "$IP:45780" --local "$IP:45782" --key-file "$OUT/pair.key" \
  --lab "$PWD/network-lab/video" --python "$PY" --source synthetic --width 1920 --height 1080 --fps 30 \
  --log-file "$OUT/host.log" > "$OUT/host.stdout" 2>&1 &
HOST=$!
sleep 3
xcrun simctl io "$UDID" recordVideo --codec h264 --force "$OUT/ios-probe.mp4" > "$OUT/record.log" 2>&1 &
RECORDER=$!
sleep 2
xcrun simctl launch "$UDID" org.nearrtc.probe
sleep $((SECONDS + 8))
kill -INT "$RECORDER" 2>/dev/null || true
wait "$RECORDER" 2>/dev/null || true
kill "$HOST" "$DIRECTORY" 2>/dev/null || true
wait 2>/dev/null || true
if [ -f "$DATA/Documents/probe.log" ]; then
  /usr/bin/grep -E "viewer-summary|present-base|probe \{" "$DATA/Documents/probe.log" | tail -8 || true
  /usr/bin/grep -E "viewer-stats" "$DATA/Documents/probe.log" | tail -3 || true
else
  echo "no probe.log: the app did not get as far as its configuration"
  ls -t ~/Library/Logs/DiagnosticReports/ 2>/dev/null | /usr/bin/grep -i nearrtc | head -2
fi
tail -3 "$OUT/host.log" || true
ls -la "$OUT/ios-probe.mp4" || true
echo "IOS-PROBE-DONE $(date '+%H:%M:%S')"
