#!/usr/bin/env bash
# lab.sh — single entry point for the nearrtc- network lab (Slice H).
#
# It wraps the other scripts in this directory; every mutation is executed
# by netns-up.sh, netem-apply.sh, verify-rtt.sh and netns-down.sh, which
# own the safety guards (root, host namespace, nearrtc- prefix, host
# default-route interface). This script never invokes ip or tc itself.
#
# Usage:
#   lab.sh [--print] up
#   lab.sh [--print] apply [--phase 1|2] PROFILE
#   lab.sh [--print] verify [--phase 1|2] [--samples N] PROFILE
#   lab.sh [--print] down
#   lab.sh [--print] all [--phase 1|2] [--samples N] PROFILE
#
# --print (or NEARRTC_PRINT=1) is a dry run: the full command sequence is
# printed as `+ ...` lines instead of being executed, so it needs neither
# root nor iproute2.
#
# `all` = up -> apply -> verify -> down. Its EXIT trap tears the lab down
# if any stage fails (a failed RTT check included), so an interrupted run
# never leaves an impaired lab behind.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
. "$SCRIPT_DIR/lib.sh"

usage() {
	cat <<'USAGE'
usage: lab.sh [--print] up
       lab.sh [--print] apply [--phase 1|2] PROFILE
       lab.sh [--print] verify [--phase 1|2] [--samples N] PROFILE
       lab.sh [--print] down
       lab.sh [--print] all [--phase 1|2] [--samples N] PROFILE

  PROFILE    N00..N07 (docs/NETWORK_TEST_MATRIX.md)
  --phase    N05 only: 1 = 50ms/0%/35Mbps leg, 2 = 400ms/20%/8Mbps leg
  --samples  pings per verify step, default 10
  --print    dry run: print every command instead of executing it

Subcommands map 1:1 onto the scripts in this directory:
  up      netns-up.sh                          down   netns-down.sh
  apply   netem-apply.sh (host context)        verify verify-rtt.sh (host context)
  all     up -> apply -> verify -> down (tears down on any failure)
USAGE
}

die_usage() {
	usage >&2
	nearrtc_die "$*"
}

PRINT=0
if [[ ${1:-} == "--print" ]]; then
	PRINT=1
	export NEARRTC_PRINT=1
	shift
fi

CMD=${1:-}
[[ -n $CMD ]] || die_usage "no subcommand (up|apply|verify|down|all)"
shift

case $CMD in
-h | --help)
	usage
	exit 0
	;;
up | down | apply | verify | all) ;;
*) die_usage "unknown subcommand: $CMD" ;;
esac

# Everything this wrapper drives runs in the host context (--local
# variants of netem-apply.sh / verify-rtt.sh are run directly inside the
# namespace, never through here).
nearrtc_preflight_host_ns
# Fail fast with one consistent message; the workers re-check anyway.
# Dry runs execute nothing, so they are skipped by these guards.
nearrtc_preflight_root

stage() { # SCRIPT ARGS...
	local script=$1
	shift
	printf '=== lab %s: %s\n' "$CMD" "$script"
	"$SCRIPT_DIR/$script" "$@"
}

if [[ $CMD == all ]]; then
	FLAGS=() # accepted by both netem-apply.sh and verify-rtt.sh
	PROFILE=""
	while [[ $# -gt 0 ]]; do
		case $1 in
		--phase | --samples)
			[[ $# -ge 2 ]] || nearrtc_die "$1 needs a value"
			FLAGS+=("$1" "$2")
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
	[[ -n $PROFILE ]] || die_usage "all needs a PROFILE (N00..N07)"
	nearrtc_profile_row "$PROFILE" >/dev/null # dies on unknown ids

	if ((PRINT)); then
		stage netns-up.sh
		stage netem-apply.sh ${FLAGS+"${FLAGS[@]}"} "$PROFILE"
		stage verify-rtt.sh ${FLAGS+"${FLAGS[@]}"} "$PROFILE"
		stage netns-down.sh
		echo "dry run: nothing executed (NEARRTC_PRINT=1)"
		exit 0
	fi

	# `all` owns the lab lifetime: on any failure — a failing RTT check
	# included — tear it back down so nothing half-impaired survives.
	teardown_on_failure() {
		local rc=$?
		if ((rc != 0)); then
			echo "lab.sh: 'all' failed (rc=$rc), tearing the lab down" >&2
			"$SCRIPT_DIR/netns-down.sh" >/dev/null 2>&1 || true
		fi
	}
	trap teardown_on_failure EXIT

	stage netns-up.sh
	stage netem-apply.sh ${FLAGS+"${FLAGS[@]}"} "$PROFILE"
	stage verify-rtt.sh ${FLAGS+"${FLAGS[@]}"} "$PROFILE"
	stage netns-down.sh
	trap - EXIT
	echo "lab done: $PROFILE applied, verified and torn down"
	exit 0
fi

# Single subcommands: hand over to the worker script with the remaining
# arguments untouched (it owns validation of flags and the profile id).
case $CMD in
up) exec "$SCRIPT_DIR/netns-up.sh" "$@" ;;
down) exec "$SCRIPT_DIR/netns-down.sh" "$@" ;;
apply) exec "$SCRIPT_DIR/netem-apply.sh" "$@" ;;
verify) exec "$SCRIPT_DIR/verify-rtt.sh" "$@" ;;
esac
