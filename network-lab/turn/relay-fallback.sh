#!/usr/bin/env bash
# Relay fallback interoperability scenario (ISSUES.md item 15).
#
# 1. Direct baseline: host/host candidate pair, no TURN.
# 2. Relay-only: iceTransportPolicy=relay through the local coturn.
# 3. Negative: relay-only with no TURN must fail.
# 4. Userspace impairment: measured UDP RTT with delay injected on a real socket.
# 5. Optional privileged WireGuard path when NEARTC_TURN_PRIVILEGED=1.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TURN_DIR="$ROOT/network-lab/turn"
RUN_DIR="${NEARTC_TURN_RUN_DIR:-$TURN_DIR/run}"
PORT="${NEARTC_TURN_PORT:-3478}"
USER_NAME="${NEARTC_TURN_USER:-neartc}"
CRED="${NEARTC_TURN_CRED:-neartcsecret}"
DIRECT_JSON="$RUN_DIR/direct-result.json"
RELAY_JSON="$RUN_DIR/relay-result.json"
NEG_JSON="$RUN_DIR/relay-negative.json"
IMPAIR_JSON="$RUN_DIR/impair-result.json"
PROXY_PID=""

mkdir -p "$RUN_DIR"

cleanup() {
  if [[ -n "$PROXY_PID" ]] && kill -0 "$PROXY_PID" 2>/dev/null; then
    kill "$PROXY_PID" 2>/dev/null || true
  fi
  bash "$TURN_DIR/turn-down.sh" >/dev/null || true
}
trap cleanup EXIT

bash "$TURN_DIR/turn-up.sh"

echo "== direct baseline =="
node "$ROOT/web-rtc/run-interop.mjs" --json "$DIRECT_JSON" --expect-pair host

echo "== relay fallback =="
node "$ROOT/web-rtc/run-interop.mjs" \
  --json "$RELAY_JSON" \
  --turn "127.0.0.1:${PORT}" \
  --turn-user "$USER_NAME" \
  --turn-cred "$CRED" \
  --ice-policy relay \
  --expect-pair relay

echo "== relay without TURN must fail =="
if node "$ROOT/web-rtc/run-interop.mjs" \
  --json "$NEG_JSON" \
  --timeout 8000 \
  --ice-policy relay; then
  echo "error: relay-only ICE succeeded without a TURN server" >&2
  exit 1
fi
echo "negative check: relay-only without TURN failed as required"

echo "== measured userspace impairment =="
python3 "$TURN_DIR/udp-impair-proxy.py" \
  --listen 127.0.0.1:34780 \
  --echo \
  --delay-ms 40 \
  --jitter-ms 5 \
  --seed 7 \
  >"$RUN_DIR/impair-proxy.log" 2>&1 &
PROXY_PID=$!
sleep 0.2
python3 "$TURN_DIR/measure-impair.py" --target 127.0.0.1:34780 --count 12 --json "$IMPAIR_JSON"
python3 - "$IMPAIR_JSON" <<'PY'
import json, sys
report = json.load(open(sys.argv[1], encoding="utf-8"))
median = report["rtt_ms"]["median"]
if median is None or median < 30:
    raise SystemExit(f"impaired RTT median {median} ms is below the 40 ms delay budget")
print(f"impaired path median RTT {median:.3f} ms (delay 40 ms ± 5 ms)")
PY

if [[ "${NEARTC_TURN_PRIVILEGED:-0}" == "1" ]]; then
  echo "== privileged WireGuard path =="
  sudo bash "$TURN_DIR/wg-path.sh" all
fi

echo "relay fallback: PASS"
echo "direct result: $DIRECT_JSON"
echo "relay result:  $RELAY_JSON"
echo "impair result: $IMPAIR_JSON"
