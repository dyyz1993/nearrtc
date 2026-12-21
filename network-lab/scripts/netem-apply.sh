#!/usr/bin/env bash
# netem-apply.sh — apply one N00-N07 impairment profile to the nearrtc-
# lab namespaces with tc netem.
#
# The matrix RTT is a round-trip target, so each direction is configured
# with roughly half of it (rtt/2); verify-rtt.sh checks the measured
# round trip against the full target. Jitter, loss and rate are per
# direction, as documented in docs/NETWORK_TEST_MATRIX.md.
#
# Usage (host context — applies to both directions of the lab pair):
#   netem-apply.sh [--phase 1|2] PROFILE
# Usage (inside a nearrtc-* namespace — applies to that namespace only):
#   netem-apply.sh --local [--phase 1|2] PROFILE
#
# Profile realisation:
#   N00-N04  symmetric netem: delay rtt/2 [jitter], loss N%, rate Nmbit
#   N05      step change: --phase 1 = N01 leg, --phase 2 = N04 leg
#   N06      burst loss via netem Gilbert-Elliot (see spec_for_row)
#   N07      asymmetric: a->b 150ms/20ms/5%/8Mbit, b->a 50ms/5ms/1%/35Mbit
#            (150ms + 50ms = 200ms RTT, uplink/downlink mismatch)
#
# Honors NEARRTC_PRINT=1 (set by `lab.sh --print apply ...`): prints the
# commands instead of executing them, needs no root or iproute2.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
. "$SCRIPT_DIR/lib.sh"

usage() {
	cat <<'USAGE'
usage: netem-apply.sh [--phase 1|2] PROFILE
       netem-apply.sh --local [--phase 1|2] PROFILE

  PROFILE   N00..N07 (docs/NETWORK_TEST_MATRIX.md)
  --phase   N05 only: 1 = 50ms/0%/35Mbps leg, 2 = 400ms/20%/8Mbps leg
  --local   configure only the nearrtc-* namespace this script runs in;
            refuses to run anywhere else (host context is the default)

Dry run: `lab.sh --print apply ...` or export NEARRTC_PRINT=1.
USAGE
}

LOCAL=0
PHASE="1"
PROFILE=""
while [[ $# -gt 0 ]]; do
	case $1 in
	--local) LOCAL=1 ;;
	--phase)
		[[ $# -ge 2 ]] || nearrtc_die "--phase needs 1 or 2"
		PHASE=$2
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		[[ -z $PROFILE ]] || nearrtc_die "unexpected argument: $1"
		PROFILE=$1
		;;
	esac
	shift
done
[[ -n $PROFILE ]] || {
	usage >&2
	nearrtc_die "no profile given"
}
case $PHASE in
1 | 2) ;;
*) nearrtc_die "--phase must be 1 or 2" ;;
esac

# --- context guards --------------------------------------------------------
nearrtc_preflight_root

APPLIED=()
cleanup() {
	local rc=$?
	# On failure, clear any qdisc we managed to set so the lab pair never
	# ends up half-impaired. Dry runs executed nothing.
	if ((rc != 0)) && [[ $NEARRTC_PRINT != 1 && ${#APPLIED[@]} -gt 0 ]]; then
		local entry ns ifc
		for entry in "${APPLIED[@]}"; do
			ns=${entry%%|*}
			ifc=${entry##*|}
			ip netns exec "$ns" tc qdisc del dev "$ifc" root >/dev/null 2>&1 || true
		done
	fi
}
trap cleanup EXIT

if ((LOCAL)); then
	if [[ $NEARRTC_PRINT == 1 ]]; then
		NS=$NEARRTC_NS_A
		IFACE=$NEARRTC_IF_A
	else
		NS=$(nearrtc_require_inside_nearrtc_ns)
		nearrtc_require_cmds ip tc
		# Exactly one data interface, and only if it carries the lab prefix.
		local_ifs=$(ip -o link show |
			awk -F': ' '$2 != "lo" {sub(/@.*/, "", $2); print $2}' | sort -u)
		count=$(printf '%s\n' "$local_ifs" | grep -c . || true)
		if [[ -z $local_ifs || $count -ne 1 ]]; then
			nearrtc_die "refusing: --local needs exactly one data interface in '$NS', found: ${local_ifs:-none}"
		fi
		IFACE=$local_ifs
		if [[ $IFACE != "$NEARRTC_PREFIX"* ]]; then
			nearrtc_die "refusing: '$IFACE' lacks the ${NEARRTC_PREFIX} prefix — the lab never touches other interfaces"
		fi
	fi
else
	nearrtc_preflight_host_ns
	nearrtc_require_cmds ip tc
	if [[ $NEARRTC_PRINT != 1 ]]; then
		nearrtc_ns_exists "$NEARRTC_NS_A" ||
			nearrtc_die "lab is down: run netns-up.sh first (no $NEARRTC_NS_A)"
		nearrtc_ns_exists "$NEARRTC_NS_B" ||
			nearrtc_die "lab is down: run netns-up.sh first (no $NEARRTC_NS_B)"
	fi
	NS=$NEARRTC_NS_A
	IFACE=$NEARRTC_IF_A
fi

# --- profile resolution ----------------------------------------------------
row=$(nearrtc_profile_row "$PROFILE")
[[ -n $row ]] || nearrtc_die "profile '$PROFILE' is not in the lib.sh table"

# N07 legs: RTT 150ms + 50ms = 200ms, mismatched jitter/loss/rate.
N07_UP_HALF=150 N07_UP_JITTER=20 N07_UP_LOSS="loss 5%" N07_UP_RATE=8
N07_DOWN_HALF=50 N07_DOWN_JITTER=5 N07_DOWN_LOSS="loss 1%" N07_DOWN_RATE=35

# spec_for_row ID -> HALF, JITTER, LOSS_SPEC, RATE, RTT_TARGET
spec_for_row() {
	local id=$1 rtt jit l rt
	IFS='|' read -r id rtt jit l rt _ < <(nearrtc_profile_row "$id")
	HALF=$(((rtt + 1) / 2)) # roughly half the RTT per direction
	JITTER=$jit
	RATE=$rt
	RTT_TARGET=$rtt
	if [[ $l == burst ]]; then
		# N06 Gilbert-Elliot: p=1%, r=8% -> ~12.5-packet bad runs at 90%
		# loss, 0% in good runs: ~10% average loss arriving in bursts.
		LOSS_SPEC="loss gemodel 1% 8% 90% 0%"
	else
		LOSS_SPEC="loss ${l}%"
	fi
}

TARGETS=() # ns|iface|half|jitter|loss_spec|rate
add_target() { TARGETS+=("$1|$2|$3|$4|$5|$6"); }
add_symmetric_targets() {
	if ((LOCAL)); then
		add_target "$NS" "$IFACE" "$HALF" "$JITTER" "$LOSS_SPEC" "$RATE"
	else
		add_target "$NEARRTC_NS_A" "$NEARRTC_IF_A" "$HALF" "$JITTER" "$LOSS_SPEC" "$RATE"
		add_target "$NEARRTC_NS_B" "$NEARRTC_IF_B" "$HALF" "$JITTER" "$LOSS_SPEC" "$RATE"
	fi
}

LEG_NOTE=""
case $PROFILE in
N00 | N01 | N02 | N03 | N04 | N06)
	spec_for_row "$PROFILE"
	add_symmetric_targets
	;;
N05)
	case $PHASE in
	1) LEG=N01 ;;
	*) LEG=N04 ;;
	esac
	spec_for_row "$LEG"
	LEG_NOTE=" (N05 $PHASE: $LEG leg)"
	add_symmetric_targets
	;;
N07)
	RTT_TARGET=200
	if ((LOCAL)); then
		if [[ $NS == "$NEARRTC_NS_A" ]]; then
			add_target "$NS" "$IFACE" "$N07_UP_HALF" "$N07_UP_JITTER" "$N07_UP_LOSS" "$N07_UP_RATE"
		else
			add_target "$NS" "$IFACE" "$N07_DOWN_HALF" "$N07_DOWN_JITTER" "$N07_DOWN_LOSS" "$N07_DOWN_RATE"
		fi
	else
		add_target "$NEARRTC_NS_A" "$NEARRTC_IF_A" "$N07_UP_HALF" "$N07_UP_JITTER" "$N07_UP_LOSS" "$N07_UP_RATE"
		add_target "$NEARRTC_NS_B" "$NEARRTC_IF_B" "$N07_DOWN_HALF" "$N07_DOWN_JITTER" "$N07_DOWN_LOSS" "$N07_DOWN_RATE"
	fi
	;;
esac

# Never configure the host default-route interface, whatever it is.
unique_ifaces=$(printf '%s\n' "${TARGETS[@]}" | cut -d'|' -f2 | sort -u)
# shellcheck disable=SC2086
nearrtc_refuse_host_default_iface $unique_ifaces

# --- apply -----------------------------------------------------------------
NEARRTC_NETEM_ARGS=()
nearrtc_build_netem() { # HALF_RTT_MS JITTER_MS LOSS_SPEC RATE_MBPS
	NEARRTC_NETEM_ARGS=(limit 5000 delay "$1ms")
	# jitter of 0 is the tc default; omit it so N00 stays perfectly clean
	if (($2 > 0)); then
		NEARRTC_NETEM_ARGS+=("$2ms")
	fi
	local words
	read -r -a words <<<"$3"
	NEARRTC_NETEM_ARGS+=("${words[@]}" rate "$4mbit")
}

apply_one() { # ns iface
	nearrtc_netns_run "$1" tc qdisc replace dev "$2" root \
		handle "$NEARRTC_QDISC_HANDLE" netem "${NEARRTC_NETEM_ARGS[@]}"
	APPLIED+=("$1|$2")
}

IFS='|' read -r _ _ _ _ _ PURPOSE <<<"$row"
printf 'profile %s (%s)%s: target RTT %sms, ~%sms per direction\n' \
	"$PROFILE" "$PURPOSE" "$LEG_NOTE" "$RTT_TARGET" "$((RTT_TARGET / 2))"

for t in "${TARGETS[@]}"; do
	IFS='|' read -r tns tif half jit loss rate <<<"$t"
	nearrtc_build_netem "$half" "$jit" "$loss" "$rate"
	apply_one "$tns" "$tif"
	printf '  %s %s: delay %sms jitter %sms %s rate %smbit\n' \
		"$tns" "$tif" "$half" "$jit" "$loss" "$rate"
done

if [[ $NEARRTC_PRINT == 1 ]]; then
	echo "dry run: nothing executed (NEARRTC_PRINT=1)"
else
	echo "next: verify-rtt.sh $PROFILE${LEG_NOTE:+ (N05: pass --phase)}"
fi
