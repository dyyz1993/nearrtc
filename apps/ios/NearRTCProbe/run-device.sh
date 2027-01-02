#!/bin/zsh
# The iOS probe on a real iPhone against a synthetic host on this Mac: the
# simulator runner (run-sim.sh) with devicectl in place of simctl. The app is
# installed once (sign-device.sh, then `devicectl device install app`); each
# pass writes Documents/probe.json into the app container, starts the pairing
# directory and the host, launches the app, and pulls Documents/probe.log.
#   OUT=~/Project/temporary/nearrtc-mobile-local/ios OUT=<dir> SECONDS=40 FPS=30 [KBPS=] [SHAPE=] \
#     apps/ios/NearRTCProbe/run-device.sh <pass-name>
set -u
NAME=${1:?usage: run-device.sh <pass-name>}
OUT=${OUT:?OUT=<dir> with NearRTCProbe.app}
SECONDS_=${SECONDS:-40}
FPS=${FPS:-30}
KBPS=${KBPS:-8000}
SHAPE=${SHAPE:-}
UDID=${UDID:-00008110-000E39D62106801E}
BUNDLE=org.nearrtc.probe
T=$HOME/Project/temporary/nearrtc-mobile-local
W=$HOME/Project/temporary/nearrtc-worktrees/mobile-probe
PY=/usr/local/bin/python3.14
BIN=${BIN:-$T/bin/NearRTCHost}
[ -x "$BIN" ] || { echo "no host binary at $BIN"; exit 2; }
[ -d "$OUT/NearRTCProbe.app" ] || { echo "no signed app at $OUT/NearRTCProbe.app"; exit 2; }
[ -e /tmp/nearo-xiaomi-hold ] && { echo "实验台在量（/tmp/nearo-xiaomi-hold）"; exit 2; }
LOAD=$(sysctl -n vm.loadavg | sed -E 's/^\{ ?//; s/ .*//' | tr -d ',')
if (( ${HOSTMAXLOAD:-8} > 0 && LOAD >= ${HOSTMAXLOAD:-8} )); then
  print -u2 -- "本机 1 分钟负载 ${LOAD} ≥ ${HOSTMAXLOAD:-8}：宿主会丢帧，这一遍不跑"; exit 6
fi
WORKER=$W/crates/target/release/neartc-video
if [ -x "$WORKER" ] && [ -n "$(find "$W/crates/nearrtc-netlab/src" "$W/crates/nearrtc-probe/src" -newer "$WORKER" -print -quit 2>/dev/null)" ]; then
  print -u2 -- "worker 比源码旧，这一遍量的是旧代码（exit 7）"; exit 7
fi
xcrun devicectl list devices 2>/dev/null | /usr/bin/grep -q "$UDID.*available" || { echo "iPhone $UDID 不在（没插 / 没配对 / 没解锁）"; exit 3; }
mkdir -p "$OUT"
print -- "host load ${LOAD}; worker $(shasum -a 256 "$WORKER" 2>/dev/null | LC_ALL=C cut -c1-12)"
if ! xcrun devicectl device info apps --device "$UDID" 2>/dev/null | /usr/bin/grep -q "$BUNDLE"; then
  xcrun devicectl device install app --device "$UDID" "$OUT/NearRTCProbe.app" 2>&1 | tail -2
fi
IP=$(ipconfig getifaddr en0)
# The probe's configuration: the pairing key rides the file into the app
# container, never a command line.
/usr/bin/python3 -I - "$OUT/probe.json" "$HOME/.nearrtc-pair.key" "$IP" "$SECONDS_" <<'PY'
import json, sys
path, key, ip, seconds = sys.argv[1:]
config = {"directory": f"{ip}:45780", "local": "0.0.0.0:45781", "key": open(key).read().strip(),
          "input": f"{ip}:45790", "probe": 0.7, "runSeconds": float(seconds), "logFile": "probe.log"}
json.dump(config, open(path, "w"))
PY
chmod 600 "$OUT/probe.json"
xcrun devicectl device copy to --device "$UDID" --source "$OUT/probe.json" --destination Documents/probe.json \
  --domain-type appDataContainer --domain-identifier "$BUNDLE" 2>&1 | /usr/bin/grep -i -E 'error|fail' || true
if ! kill -0 "$(cat $T/directory.pid 2>/dev/null)" 2>/dev/null; then
  (cd $W && NEARRTC_PAIR_KEY=$(cat ~/.nearrtc-pair.key) nohup $PY -B network-lab/video/resumption.py directory $IP:45780 > $T/directory.log 2>&1 & echo $! > $T/directory.pid)
  sleep 1
fi
HOSTARGS=(--directory $IP:45780 --local $IP:45782 --key-file ~/.nearrtc-pair.key --lab $W/network-lab/video --python $PY
  --source synthetic --width 1920 --height 1080 --fps $FPS --kbps $KBPS --probe-window never --run-seconds $((SECONDS_ + 12))
  --log-file $OUT/$NAME.host.log)
[ -n "$SHAPE" ] && HOSTARGS+=(--shape "$SHAPE")
(cd $T && nohup $BIN "${HOSTARGS[@]}" > $OUT/$NAME.host.out 2>&1 & echo $! > $OUT/$NAME.host.pid)
HOSTPID=$(cat $OUT/$NAME.host.pid)
print -- "host pid $HOSTPID ($IP), fps $FPS, kbps $KBPS, shape '${SHAPE:-none}'"
sleep 4
xcrun devicectl device process launch --terminate-existing --device "$UDID" "$BUNDLE" 2>&1 | /usr/bin/grep -v -i 'WARNING' | tail -1
sleep $((SECONDS_ + 6))
xcrun devicectl device copy from --device "$UDID" --source Documents/probe.log --destination "$OUT/$NAME.probe.log" \
  --domain-type appDataContainer --domain-identifier "$BUNDLE" 2>&1 | /usr/bin/grep -i -E 'error|fail' || true
kill "$HOSTPID" 2>/dev/null; wait "$HOSTPID" 2>/dev/null
if [ -s "$OUT/$NAME.probe.log" ]; then
  /usr/bin/grep -a -E "viewer-summary|present-base|probe \{" "$OUT/$NAME.probe.log" | tail -6
  /usr/bin/grep -a -E "viewer-stats" "$OUT/$NAME.probe.log" | tail -2
else
  echo "no probe.log pulled"
fi
/usr/bin/grep -a -E 'host-stats' "$OUT/$NAME.host.log" | tail -2 | LC_ALL=C cut -c1-200
echo "IOS-DEVICE-DONE $NAME $(date '+%H:%M:%S')"
