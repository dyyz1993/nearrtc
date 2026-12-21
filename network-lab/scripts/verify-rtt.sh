#!/usr/bin/env bash
# verify-rtt.sh — ping across the nearrtc- lab and compare the measured
# RTT against the matrix target of the applied profile.
#
# netem-apply.sh configures roughly half the RTT per direction, so the
# measured round trip must land on the matrix target within
# TOLERANCE_MS = jitter + max(target/10, 5ms). N07 uses its own target
# (150ms + 50ms = 200ms) and a generous tolerance because its jitter is
# asymmetric by definition.
#
# Usage:
#   verify-rtt.sh [--phase 1|2] [--samples N] PROFILE      (host context)
#   verify-rtt.sh --local [--phase 1|2] [--samples N] PROFILE
#
# --samples defaults to 10 (the matrix asks for at least 10 runs for
# engineering comparisons; with N03/N04 loss up to 20% several pings may
# be lost, so the average is computed over received replies only).
#
# Honors NEARRTC_PRINT=1: prints the ping command and the planned check
# without executing anything.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
. "$SCRIPT_DIR/lib.sh"

usage() {
	cat <<'USAGE'
usage: verify-rtt.sh [--phase 1|2] [--samples N] PROFILE
       verify-rtt.sh --local [--phase 1|2] [--samples N] PROFILE

  PROFILE    N00..N07 (docs/NETWORK_TEST_MATRIX.md)
  --phase    N05 only: which leg to verify (1 = N01 leg, 2 = N04 leg)
  --samples  pings to send, default 10
  --local    ping from inside the nearrtc-* namespace this runs in;
             refuses to run anywhere else (host context is the default)

Exit 0 when the measured average RTT is within tolerance.
USAGE
}

SAMPLES=10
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
	--samples)
		[[ $# -ge 2 ]] || nearrtc_die "--samples needs a number"
		SAMPLES=$2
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
[[ $SAMPLES =~ ^[0-9]+$ && $SAMPLES -ge 1 ]] || nearrtc_die "--samples must be a positive integer"
case $PHASE in
1 | 2) ;;
*) nearrtc_die "--phase must be 1 or 2" ;;
esac

PING_PID=""
PING_OUT=""
cleanup() {
	# Kill a still-running ping and drop the temp capture file.
	if [[ -n $PING_PID ]] && kill -0 "$PING_PID" 2>/dev/null; then
		kill "$PING_PID" 2>/dev/null || true
		wait "$PING_PID" 2>/dev/null || true
	fi
	rm -f "${PING_OUT:-}" 2>/dev/null || true
}
trap cleanup EXIT

# --- context guards --------------------------------------------------------
nearrtc_preflight_root

if ((LOCAL)); then
	if [[ $NEARRTC_PRINT == 1 ]]; then
		NS=$NEARRTC_NS_A
	else
		NS=$(nearrtc_require_inside_nearrtc_ns)
		nearrtc_require_cmds ping
	fi
	case $NS in
	"$NEARRTC_NS_A") PEER=$NEARRTC_ADDR_B ;;
	"$NEARRTC_NS_B") PEER=$NEARRTC_ADDR_A ;;
	*) nearrtc_die "refusing: '$NS' is not a known lab namespace" ;;
	esac
else
	nearrtc_preflight_host_ns
	nearrtc_require_cmds ip ping
	if [[ $NEARRTC_PRINT != 1 ]]; then
		nearrtc_ns_exists "$NEARRTC_NS_A" ||
			nearrtc_die "lab is down: run netns-up.sh first (no $NEARRTC_NS_A)"
	fi
	NS=$NEARRTC_NS_A
	PEER=$NEARRTC_ADDR_B
fi

# --- resolve target and tolerance from the profile table -------------------
row=$(nearrtc_profile_row "$PROFILE")
[[ -n $row ]] || nearrtc_die "profile '$PROFILE' is not in the lib.sh table"
IFS='|' read -r _ RTT_MS JITTER_MS _ _ PURPOSE <<<"$row"

if [[ $PROFILE == N05 ]]; then
	case $PHASE in
	1) LEG=N01 ;;
	*) LEG=N04 ;;
	esac
	IFS='|' read -r _ RTT_MS JITTER_MS _ _ _ < <(nearrtc_profile_row "$LEG")
	PURPOSE="$PURPOSE (N05 $PHASE: $LEG leg)"
elif [[ $PROFILE == N07 ]]; then
	# Asymmetric legs: 150ms + 50ms halves, jitter/loss differ per direction.
	RTT_MS=200
	JITTER_MS=20
	PURPOSE="$PURPOSE (150+50ms legs)"
fi

TARGET_MS=$RTT_MS
SLACK_MS=$((TARGET_MS / 10))
if ((SLACK_MS < 5)); then
	SLACK_MS=5
fi
TOLERANCE_MS=$((JITTER_MS + SLACK_MS))

printf 'profile %s (%s): target RTT %sms, tolerance +/-%sms, %s samples\n' \
	"$PROFILE" "$PURPOSE" "$TARGET_MS" "$TOLERANCE_MS" "$SAMPLES"

ping_cmd=(ping -q -c "$SAMPLES" -i 0.2 -W 5 "$PEER")

if [[ $NEARRTC_PRINT == 1 ]]; then
	if ((LOCAL)); then
		nearrtc_run "${ping_cmd[@]}"
	else
		nearrtc_netns_run "$NS" "${ping_cmd[@]}"
	fi
	echo "dry run: would compare measured avg RTT against ${TARGET_MS}ms +/-${TOLERANCE_MS}ms"
	exit 0
fi

# --- measure ----------------------------------------------------------------
PING_OUT=$(mktemp)
if ((LOCAL)); then
	ping "${ping_cmd[@]}" >"$PING_OUT" 2>&1 &
else
	# plain exec here (not nearrtc_netns_run): output must be captured
	ip netns exec "$NS" "${ping_cmd[@]}" >"$PING_OUT" 2>&1 &
fi
PING_PID=$!
wait "$PING_PID" || true # ping exits nonzero on loss; the parse decides
PING_PID=""

avg=$(awk -F'=' '/min\/avg\/max/ {split($2, a, "/"); gsub(/ /, "", a[1]); print a[1]}' "$PING_OUT")
if [[ -z $avg ]]; then
	nearrtc_die "no RTT samples received (${SAMPLES} pings to $PEER all lost, or ping failed)"
fi

printf 'measured RTT: %sms (avg of received replies)\n' "$avg"
if awk -v m="$avg" -v t="$TARGET_MS" -v tol="$TOLERANCE_MS" \
	'BEGIN { exit !(m >= t - tol && m <= t + tol) }'; then
	echo "PASS: measured RTT within target ${TARGET_MS}ms +/-${TOLERANCE_MS}ms"
else
	nearrtc_die "FAIL: measured ${avg}ms outside target ${TARGET_MS}ms +/-${TOLERANCE_MS}ms"
fi
