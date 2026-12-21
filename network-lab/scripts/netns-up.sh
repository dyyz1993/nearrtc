#!/usr/bin/env bash
# netns-up.sh — create the isolated nearrtc- lab namespaces.
#
# Topology: two network namespaces joined by a single veth pair. The
# host stack (default route, existing interfaces) is never touched.
#
#   host namespace (read-only for this lab)
#     +-- netns nearrtc-a : lo + nearrtc-a0  10.77.0.1/24
#     +-- netns nearrtc-b : lo + nearrtc-b0  10.77.0.2/24
#
# Safety: refuses to run as non-root or inside any named namespace, and
# never configures an interface without the nearrtc- prefix — in
# particular never the host default-route interface. The EXIT trap rolls
# back everything created so far if any step fails.
#
# Dry run: export NEARRTC_PRINT=1 (or use `lab.sh --print up`).

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
. "$SCRIPT_DIR/lib.sh"

usage() {
	cat <<'USAGE'
usage: netns-up.sh [--help]

Create netns nearrtc-a (10.77.0.1) and netns nearrtc-b (10.77.0.2)
joined by a veth pair. Subnet override: NEARRTC_SUBNET=10.77.0.
USAGE
}

COMMITTED=0
cleanup() {
	# Roll back on any path that did not complete successfully. Dry runs
	# executed nothing, so there is nothing to roll back.
	if [[ $COMMITTED != 1 && $NEARRTC_PRINT != 1 ]]; then
		nearrtc_teardown
	fi
}
trap cleanup EXIT

case ${1:-} in
""|-h|--help) usage ;;
*) usage >&2; nearrtc_die "unknown argument: $1" ;;
esac

nearrtc_preflight_root
nearrtc_preflight_host_ns
nearrtc_require_cmds ip tc ping

# Refuse before creating anything if our host-side veth names could
# collide with the host default-route device.
nearrtc_refuse_host_default_iface "$NEARRTC_IF_A" "$NEARRTC_IF_B"

if nearrtc_ns_exists "$NEARRTC_NS_A" || nearrtc_ns_exists "$NEARRTC_NS_B"; then
	nearrtc_die "refusing: ${NEARRTC_NS_A}/${NEARRTC_NS_B} already exist — run netns-down.sh first"
fi

nearrtc_run ip netns add "$NEARRTC_NS_A"
nearrtc_run ip netns add "$NEARRTC_NS_B"
nearrtc_run ip link add "$NEARRTC_IF_A" type veth peer name "$NEARRTC_IF_B"
nearrtc_run ip link set "$NEARRTC_IF_A" netns "$NEARRTC_NS_A"
nearrtc_run ip link set "$NEARRTC_IF_B" netns "$NEARRTC_NS_B"
nearrtc_run ip -n "$NEARRTC_NS_A" addr add "$NEARRTC_ADDR_A/24" dev "$NEARRTC_IF_A"
nearrtc_run ip -n "$NEARRTC_NS_A" link set dev lo up
nearrtc_run ip -n "$NEARRTC_NS_A" link set dev "$NEARRTC_IF_A" up
nearrtc_run ip -n "$NEARRTC_NS_B" addr add "$NEARRTC_ADDR_B/24" dev "$NEARRTC_IF_B"
nearrtc_run ip -n "$NEARRTC_NS_B" link set dev lo up
nearrtc_run ip -n "$NEARRTC_NS_B" link set dev "$NEARRTC_IF_B" up

if [[ $NEARRTC_PRINT == 1 ]]; then
	echo "dry run: nothing executed (NEARRTC_PRINT=1)"
	COMMITTED=1
	exit 0
fi

if ! ip netns exec "$NEARRTC_NS_A" ping -q -c 1 -W 2 "$NEARRTC_ADDR_B" >/dev/null 2>&1; then
	nearrtc_die "smoke ping $NEARRTC_NS_A -> $NEARRTC_NS_B failed"
fi

echo "lab up: $NEARRTC_NS_A ($NEARRTC_ADDR_A) <-> $NEARRTC_NS_B ($NEARRTC_ADDR_B)"
echo "next: netem-apply.sh N00 (or: lab.sh all N00)"
COMMITTED=1
