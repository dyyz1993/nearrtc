#!/usr/bin/env bash
# Optional privileged path: two namespaces joined by WireGuard, then ping.
# WireGuard supplies the tunnel; it does not add delay or loss by itself.
set -euo pipefail

NS_A="nearrtc-ta"
NS_B="nearrtc-tb"
WG_A_ADDR="10.78.0.1/24"
WG_B_ADDR="10.78.0.2/24"
KEY_DIR="${NEARTC_TURN_RUN_DIR:-/tmp/nearrtc-turn-wg}"

need_root() {
  if [[ "$(id -u)" -ne 0 ]]; then
    echo "error: wg-path.sh needs root for netns and WireGuard" >&2
    exit 1
  fi
}

cleanup() {
  ip netns del "$NS_A" 2>/dev/null || true
  ip netns del "$NS_B" 2>/dev/null || true
  rm -rf "$KEY_DIR"
}

cmd="${1:-all}"
case "$cmd" in
  down)
    need_root
    cleanup
    echo "wg path torn down"
    exit 0
    ;;
  up|all) ;;
  *)
    echo "usage: $0 [up|down|all]" >&2
    exit 2
    ;;
esac

need_root
cleanup
mkdir -p "$KEY_DIR"
chmod 700 "$KEY_DIR"

ip netns add "$NS_A"
ip netns add "$NS_B"
ip link add veth-ta type veth peer name veth-tb
ip link set veth-ta netns "$NS_A"
ip link set veth-tb netns "$NS_B"
ip netns exec "$NS_A" ip addr add 10.77.0.1/24 dev veth-ta
ip netns exec "$NS_B" ip addr add 10.77.0.2/24 dev veth-tb
ip netns exec "$NS_A" ip link set lo up
ip netns exec "$NS_B" ip link set lo up
ip netns exec "$NS_A" ip link set veth-ta up
ip netns exec "$NS_B" ip link set veth-tb up

wg genkey | tee "$KEY_DIR/a.key" | wg pubkey > "$KEY_DIR/a.pub"
wg genkey | tee "$KEY_DIR/b.key" | wg pubkey > "$KEY_DIR/b.pub"

ip netns exec "$NS_A" ip link add wg0 type wireguard
ip netns exec "$NS_B" ip link add wg0 type wireguard
ip netns exec "$NS_A" wg set wg0 listen-port 51820 private-key "$KEY_DIR/a.key" peer "$(cat "$KEY_DIR/b.pub")" allowed-ips 10.78.0.2/32 endpoint 10.77.0.2:51821
ip netns exec "$NS_B" wg set wg0 listen-port 51821 private-key "$KEY_DIR/b.key" peer "$(cat "$KEY_DIR/a.pub")" allowed-ips 10.78.0.1/32 endpoint 10.77.0.1:51820
ip netns exec "$NS_A" ip addr add "$WG_A_ADDR" dev wg0
ip netns exec "$NS_B" ip addr add "$WG_B_ADDR" dev wg0
ip netns exec "$NS_A" ip link set wg0 up
ip netns exec "$NS_B" ip link set wg0 up

ip netns exec "$NS_A" ping -c 3 -W 2 10.78.0.2
echo "wg path: ping over WireGuard succeeded"

if [[ "$cmd" == "all" ]]; then
  cleanup
  echo "wg path torn down"
fi
