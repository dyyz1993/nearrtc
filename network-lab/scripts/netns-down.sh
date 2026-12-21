#!/usr/bin/env bash
# netns-down.sh — remove the nearrtc- lab namespaces and their netem
# qdiscs.
#
# Idempotent: safe to run when the lab is already down or only half up.
# The EXIT trap re-runs the teardown if anything above it fails midway.
# Refuses to run as non-root or inside any named namespace, and never
# deletes an interface that is the host default-route device (it only
# ever deletes the nearrtc- prefixed pair).
#
# Dry run: export NEARRTC_PRINT=1 (or use `lab.sh --print down`).

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
. "$SCRIPT_DIR/lib.sh"

usage() {
	cat <<'USAGE'
usage: netns-down.sh [--help]

Delete netns nearrtc-a and nearrtc-b (which removes their veth ends
and qdiscs), then any stray host-side half of the pair.
USAGE
}

DONE=0
cleanup() {
	# Anything short of a completed run leaves state behind: tear it down.
	if [[ $DONE != 1 && $NEARRTC_PRINT != 1 ]]; then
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
nearrtc_require_cmds ip tc

# Defensive: refuse names that would be the host default-route device.
nearrtc_refuse_host_default_iface "$NEARRTC_IF_A" "$NEARRTC_IF_B"

nearrtc_teardown

if [[ $NEARRTC_PRINT == 1 ]]; then
	echo "dry run: nothing executed (NEARRTC_PRINT=1)"
else
	echo "lab down: $NEARRTC_NS_A, $NEARRTC_NS_B removed"
fi
DONE=1
