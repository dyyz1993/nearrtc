#!/usr/bin/env bash
# Two network namespaces negotiate WebRTC across a veth pair.
# This is one machine with two stacks, not two physical hosts and not NAT.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
NODE="${NODE:-$(command -v node || true)}"
if [[ -z "$NODE" && -x /exec-daemon/node ]]; then
  NODE=/exec-daemon/node
fi
if [[ -z "$NODE" ]]; then
  echo "error: node is required" >&2
  exit 1
fi
NS_A=nearrtc-xa
NS_B=nearrtc-xb
ADDR_A=10.79.0.1
ADDR_B=10.79.0.2
HOST_A=10.79.1.2
HOST_B=10.79.2.2
RUN_DIR="${NEARTC_CROSS_HOST_DIR:-/tmp/nearrtc-cross-host}"

need_root() {
  if [[ "$(id -u)" -ne 0 ]]; then
    echo "error: cross-host.sh needs root for network namespaces" >&2
    exit 1
  fi
}

cleanup() {
  ip netns del "$NS_A" 2>/dev/null || true
  ip netns del "$NS_B" 2>/dev/null || true
  ip link del veth-xha 2>/dev/null || true
  ip link del veth-xhb 2>/dev/null || true
  if [[ -n "${SIGNAL_PID:-}" ]]; then kill "$SIGNAL_PID" 2>/dev/null || true; fi
  if [[ -n "${OFFER_PID:-}" ]]; then kill "$OFFER_PID" 2>/dev/null || true; fi
  if [[ -n "${ANSWER_PID:-}" ]]; then kill "$ANSWER_PID" 2>/dev/null || true; fi
}

need_root
cleanup
mkdir -p "$RUN_DIR"
trap cleanup EXIT

ip netns add "$NS_A"
ip netns add "$NS_B"
ip link add veth-xa type veth peer name veth-xb
ip link set veth-xa netns "$NS_A"
ip link set veth-xb netns "$NS_B"
ip netns exec "$NS_A" ip addr add "$ADDR_A/24" dev veth-xa
ip netns exec "$NS_B" ip addr add "$ADDR_B/24" dev veth-xb
ip netns exec "$NS_A" ip link set lo up
ip netns exec "$NS_B" ip link set lo up
ip netns exec "$NS_A" ip link set veth-xa up
ip netns exec "$NS_B" ip link set veth-xb up

ip link add veth-xha type veth peer name veth-xa0
ip link add veth-xhb type veth peer name veth-xb0
ip link set veth-xa0 netns "$NS_A"
ip link set veth-xb0 netns "$NS_B"
ip addr add 10.79.1.1/24 dev veth-xha
ip addr add 10.79.2.1/24 dev veth-xhb
ip link set veth-xha up
ip link set veth-xhb up
ip netns exec "$NS_A" ip addr add "$HOST_A/24" dev veth-xa0
ip netns exec "$NS_B" ip addr add "$HOST_B/24" dev veth-xb0
ip netns exec "$NS_A" ip link set veth-xa0 up
ip netns exec "$NS_B" ip link set veth-xb0 up

ip netns exec "$NS_A" ping -c 1 -W 2 "$ADDR_B" >/dev/null
# Chrome ICE often ignores interfaces that have no default route.
ip netns exec "$NS_A" ip route add default via "$ADDR_B" dev veth-xa
ip netns exec "$NS_B" ip route add default via "$ADDR_A" dev veth-xb

# Signaling lives in namespace A and is reached from B over the veth pair.
ip netns exec "$NS_A" env NEARTC_ROLE=signal NEARTC_SIGNAL=unused NEARTC_DEBUG_HOST=unused \
  NEARTC_BIND=0.0.0.0 "$NODE" "$ROOT/run-cross-host.mjs" >"$RUN_DIR/signal.port" &
SIGNAL_PID=$!
for _ in $(seq 1 50); do
  [[ -s "$RUN_DIR/signal.port" ]] && break
  sleep 0.1
done
PORT="$(tr -d '[:space:]' < "$RUN_DIR/signal.port")"
[[ "$PORT" =~ ^[0-9]+$ ]]

SIGNAL_A="http://${ADDR_A}:${PORT}"
SIGNAL_B="http://${ADDR_A}:${PORT}"

ip netns exec "$NS_B" env NEARTC_ROLE=offer NEARTC_SIGNAL="$SIGNAL_B" NEARTC_DEBUG_HOST="$HOST_B" \
  NEARTC_FORWARD_SLOT=1 "$NODE" "$ROOT/run-cross-host.mjs" >"$RUN_DIR/offer.json" &
OFFER_PID=$!
ip netns exec "$NS_A" env NEARTC_ROLE=answer NEARTC_SIGNAL="$SIGNAL_A" NEARTC_DEBUG_HOST="$HOST_A" \
  NEARTC_FORWARD_SLOT=2 "$NODE" "$ROOT/run-cross-host.mjs" >"$RUN_DIR/answer.json" &
ANSWER_PID=$!

set +e
wait "$OFFER_PID"
OFFER_RC=$?
wait "$ANSWER_PID"
ANSWER_RC=$?
set -e

python3 - "$RUN_DIR/offer.json" "$RUN_DIR/answer.json" "$RUN_DIR/result.json" <<'PY'
import json, sys
offer = json.load(open(sys.argv[1]))
answer = json.load(open(sys.argv[2]))
report = {
    "schema": "neartc-cross-host/1",
    "scope": "two network namespaces on one machine",
    "offer": offer,
    "answer": answer,
    "ok": bool(offer.get("ok") and answer.get("ok")),
}
text = json.dumps(report, indent=2)
print(text)
open(sys.argv[3], "w").write(text + "\n")
sys.exit(0 if report["ok"] else 1)
PY
