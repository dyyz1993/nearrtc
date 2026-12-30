#!/usr/bin/env bash
# p3net.sh — path-change lab for the video bench: two endpoints that can move.
#
# Topology (everything this script creates is prefixed nearrtc-p3):
#
#   host namespace: nearrtc-p3br0 10.77.0.254/24  ← the directory lives here,
#                   at a stable address both endpoints can always reach
#     +-- netns nearrtc-p3a (sender):  nearrtc-p3a1 10.77.0.1   (path 1, up)
#                                     nearrtc-p3a2 10.77.0.11  (path 2, down)
#     +-- netns nearrtc-p3b (viewer):  nearrtc-p3b1 10.77.0.2   (path 1, up)
#                                     nearrtc-p3b2 10.77.0.12  (path 2, down)
#
# Each path is a veth pair whose host end sits on the bridge, so an endpoint
# that moves keeps a route to the directory and to its peer. The host's own
# interfaces and default route are never touched.
#
#   up | down
#   a-move | b-move | ab-move | reset     move an endpoint from path 1 to
#                                           path 2 (address changes with it)
#   a-link up|down | b-link up|down       path 1 link state, address kept
#   status
#
# Needs root (passwordless sudo) and iproute2. The EXIT trap rolls back a
# failed `up`. P3_SUBNET overrides 10.77.0; the script refuses a subnet the
# host already routes. While the lab is up it sets
# net.bridge.bridge-nf-call-iptables to 0 in this network namespace (the
# fleet containers drop bridged IP in their FORWARD rules otherwise) and
# restores the saved value on `down`.
set -eu
NS_A=nearrtc-p3a; NS_B=nearrtc-p3b
IF_A1=nearrtc-p3a1; IF_A2=nearrtc-p3a2; IF_B1=nearrtc-p3b1; IF_B2=nearrtc-p3b2
R_A1=nearrtc-p3ra1; R_A2=nearrtc-p3ra2; R_B1=nearrtc-p3rb1; R_B2=nearrtc-p3rb2
BR=nearrtc-p3br0
SUBNET=${P3_SUBNET:-10.77.0}
A1=$SUBNET.1; A2=$SUBNET.11; B1=$SUBNET.2; B2=$SUBNET.12; DIR=$SUBNET.254
sudo=${SUDO:-sudo -n}
ip() { $sudo ip "$@"; }
# Bridged IP packets traverse the host's FORWARD rules while this is 1; in the
# fleet containers they are dropped there (ARP passes, ICMP does not). The lab
# turns it off for the bridge's lifetime and puts the saved value back.
NFCTL=/proc/sys/net/bridge/bridge-nf-call-iptables
nf_saved=""

nf_off() {
  nf_saved=$($sudo cat "$NFCTL" 2>/dev/null) || return 0
  $sudo sh -c "echo 0 > $NFCTL" 2>/dev/null || nf_saved=""
}

nf_restore() {
  [ -n "$nf_saved" ] || return 0
  $sudo sh -c "echo $nf_saved > $NFCTL"
  nf_saved=""
}

usage() { sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; }
case "${1:-}" in ""|help|-h) usage; exit 0 ;; esac
die() { echo "p3net: $*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || $sudo true 2>/dev/null || die "needs root or passwordless sudo"
[ -z "$(ip netns identify 2>/dev/null || true)" ] || die "refusing to run inside a named netns"
command -v ip >/dev/null || die "iproute2 missing"

teardown() {
  ip netns del "$NS_A" 2>/dev/null || true
  ip netns del "$NS_B" 2>/dev/null || true
  for i in "$R_A1" "$R_A2" "$R_B1" "$R_B2"; do ip link del "$i" 2>/dev/null || true; done
  ip link del "$BR" 2>/dev/null || true
  nf_restore
}

up() {
  [ -d "/var/run/netns/$NS_A" ] && die "$NS_A exists: run down first"
  if ip route | awk -v s="$SUBNET." 'index($1, s) == 1 { found = 1 } END { exit !found }'; then
    die "host already routes $SUBNET.0/24; set P3_SUBNET"
  fi
  COMMITTED=0
  trap 'if [ "$COMMITTED" != 1 ]; then teardown; echo "p3net: up failed, rolled back" >&2; fi' EXIT
  ip link add "$BR" type bridge
  ip addr add "$DIR/24" dev "$BR"
  ip link set "$BR" up
  ip netns add "$NS_A"
  ip netns add "$NS_B"
  for pair in "$R_A1 $IF_A1 $NS_A" "$R_A2 $IF_A2 $NS_A" "$R_B1 $IF_B1 $NS_B" "$R_B2 $IF_B2 $NS_B"; do
    set -- $pair
    ip link add "$1" type veth peer name "$2"
    ip link set "$1" master "$BR"
    ip link set "$1" up
    ip link set "$2" netns "$3"
  done
  for ns in "$NS_A" "$NS_B"; do
    ip -n "$ns" link set lo up
  done
  ip -n "$NS_A" addr add "$A1/24" dev "$IF_A1"
  ip -n "$NS_A" link set "$IF_A1" up
  ip -n "$NS_A" addr add "$A2/24" dev "$IF_A2"
  ip -n "$NS_B" addr add "$B1/24" dev "$IF_B1"
  ip -n "$NS_B" link set "$IF_B1" up
  ip -n "$NS_B" addr add "$B2/24" dev "$IF_B2"
  nf_off
  for src in "$NS_A $B1" "$NS_B $A1" "$NS_A $DIR" "$NS_B $DIR"; do
    set -- $src
    ip netns exec "$1" ping -q -c 1 -W 2 "$2" >/dev/null || die "smoke ping $1 -> $2 failed"
  done
  COMMITTED=1
  trap - EXIT
  echo "p3net up: $NS_A $A1 (alt $A2) <-> $BR $DIR <-> $NS_B $B1 (alt $B2)"
}

move() { # ns, if1, if2, label
  ip -n "$1" link set "$2" down
  ip -n "$1" link set "$3" up
  echo "$(date -u +%FT%T.%3NZ) moved $4: $2 down, $3 up"
}

link() { # ns, if, state
  ip -n "$1" link set "$2" "$3"
  echo "$(date -u +%FT%T.%3NZ) $1 $2 $3"
}

case "${1:-}" in
  up) up ;;
  down) teardown; echo "p3net down" ;;
  a-move) move "$NS_A" "$IF_A1" "$IF_A2" sender ;;
  b-move) move "$NS_B" "$IF_B1" "$IF_B2" viewer ;;
  ab-move) move "$NS_A" "$IF_A1" "$IF_A2" sender; move "$NS_B" "$IF_B1" "$IF_B2" viewer ;;
  reset) move "$NS_A" "$IF_A2" "$IF_A1" sender; move "$NS_B" "$IF_B2" "$IF_B1" viewer ;;
  a-link) link "$NS_A" "$IF_A1" "${2:?up|down}" ;;
  b-link) link "$NS_B" "$IF_B1" "${2:?up|down}" ;;
  status)
    for ns in "$NS_A" "$NS_B"; do
      echo "== $ns"; ip -n "$ns" -br addr 2>/dev/null || echo "(absent)"
    done
    echo "== host"; ip -br addr show "$BR" 2>/dev/null || echo "(no $BR)"
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac
