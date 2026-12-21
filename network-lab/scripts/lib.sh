#!/usr/bin/env bash
# lib.sh — shared helpers for the nearrtc- network lab (Slice H).
#
# Sourced by every script in this directory. It owns the lab naming, the
# N00-N07 profile table and the safety guards:
#
#   * every namespace and interface this lab creates is prefixed
#     "nearrtc-" (15-char IFNAMSIZ-safe);
#   * the host default-route interface is never configured: guard
#     functions refuse any target name that resolves as the host
#     default-route device;
#   * host-context scripts refuse to run inside a named network
#     namespace; --local scripts refuse to run outside a nearrtc- one;
#   * NEARRTC_PRINT=1 (set by `lab.sh --print`) turns every mutation
#     into a printed command instead of an execution, which is why the
#     dry run works without root or iproute2.

set -euo pipefail

NEARRTC_PREFIX="nearrtc-"
NEARRTC_NS_A="nearrtc-a"
NEARRTC_NS_B="nearrtc-b"
NEARRTC_IF_A="nearrtc-a0"
NEARRTC_IF_B="nearrtc-b0"
NEARRTC_SUBNET="${NEARRTC_SUBNET:-10.77.0}"
NEARRTC_ADDR_A="${NEARRTC_SUBNET}.1"
NEARRTC_ADDR_B="${NEARRTC_SUBNET}.2"
NEARRTC_QDISC_HANDLE="1:"
NEARRTC_PRINT="${NEARRTC_PRINT:-0}"

nearrtc_die() {
	printf 'error: %s\n' "$*" >&2
	exit 1
}

# Run a command, or only print it during a dry run.
nearrtc_run() {
	if [[ $NEARRTC_PRINT == 1 ]]; then
		printf '+ %s\n' "$*"
	else
		"$@"
	fi
}

# Run a command inside a lab namespace, or print it during a dry run.
nearrtc_netns_run() {
	local ns=$1
	shift
	if [[ $NEARRTC_PRINT == 1 ]]; then
		printf '+ ip netns exec %s %s\n' "$ns" "$*"
	else
		ip netns exec "$ns" "$@"
	fi
}

nearrtc_require_cmds() {
	# Dry runs execute nothing, so they need no tools installed.
	[[ $NEARRTC_PRINT == 1 ]] && return 0
	local c
	for c in "$@"; do
		command -v "$c" >/dev/null 2>&1 ||
			nearrtc_die "missing '$c' (install iproute2/iputils; see check-host.sh)"
	done
}

# Named network namespace this process runs in, empty when in the host
# namespace. Best effort: empty when iproute2 is absent (dry runs).
nearrtc_current_netns() {
	command -v ip >/dev/null 2>&1 || return 0
	ip netns identify 2>/dev/null || true
}

# Host context required: refuse inside any named namespace (a nearrtc-
# one or a foreign one) so lab scripts never mutate someone else's netns
# and never nest by accident. Skipped by dry runs.
nearrtc_preflight_host_ns() {
	[[ $NEARRTC_PRINT == 1 ]] && return 0
	local cur
	cur=$(nearrtc_current_netns)
	if [[ -n $cur ]]; then
		nearrtc_die "refusing: running inside network namespace '$cur' (host context required; ${NEARRTC_PREFIX}* namespaces are lab-owned)"
	fi
}

# --local mode: refuse unless running inside a nearrtc- namespace and
# echo the namespace name.
nearrtc_require_inside_nearrtc_ns() {
	[[ $NEARRTC_PRINT == 1 ]] && {
		printf '%s\n' "$NEARRTC_NS_A"
		return 0
	}
	local cur
	cur=$(nearrtc_current_netns)
	if [[ $cur != "$NEARRTC_PREFIX"* ]]; then
		nearrtc_die "refusing: --local requires running inside a ${NEARRTC_PREFIX}* namespace (found: '${cur:-host}')"
	fi
	printf '%s\n' "$cur"
}

nearrtc_preflight_root() {
	# Dry runs execute nothing, so they need no privileges.
	[[ $NEARRTC_PRINT == 1 ]] && return 0
	if [[ $EUID -ne 0 ]]; then
		nearrtc_die "refusing: must run as root (netns + tc need CAP_NET_ADMIN)"
	fi
}

# Devices the host routes through by default (v4 and v6). Empty when
# iproute2 is missing — dry runs then simply have nothing to compare.
nearrtc_host_default_ifaces() {
	command -v ip >/dev/null 2>&1 || return 0
	{
		ip route show default 2>/dev/null || true
		ip -6 route show default 2>/dev/null || true
	} | sed -n 's/.* dev \([^ ]*\).*/\1/p' | sort -u
}

# Refuse any target interface that is the host default-route device.
# The lab only ever configures nearrtc-* interfaces inside its own
# namespaces; this guard keeps that true even if a host names things in
# a hostile way.
nearrtc_refuse_host_default_iface() {
	local dev defaults
	defaults=$(nearrtc_host_default_ifaces)
	[[ -n $defaults ]] || return 0
	for dev in "$@"; do
		local h
		for h in $defaults; do
			if [[ $dev == "$h" ]]; then
				nearrtc_die "refusing: '$dev' is the host default-route interface — the lab never configures it"
			fi
		done
	done
}

nearrtc_ns_exists() {
	command -v ip >/dev/null 2>&1 || return 1
	ip netns list 2>/dev/null | awk '{print $1}' | grep -qx "$1"
}

# Remove the whole lab. Idempotent and best effort: safe to call from an
# EXIT trap on failure, from netns-down.sh, or when already down.
nearrtc_teardown() {
	nearrtc_run ip netns exec "$NEARRTC_NS_A" tc qdisc del dev "$NEARRTC_IF_A" root 2>/dev/null || true
	nearrtc_run ip netns exec "$NEARRTC_NS_B" tc qdisc del dev "$NEARRTC_IF_B" root 2>/dev/null || true
	nearrtc_run ip netns del "$NEARRTC_NS_A" 2>/dev/null || true
	nearrtc_run ip netns del "$NEARRTC_NS_B" 2>/dev/null || true
	nearrtc_run ip link del "$NEARRTC_IF_A" 2>/dev/null || true
	nearrtc_run ip link del "$NEARRTC_IF_B" 2>/dev/null || true
}

# ---------------------------------------------------------------------------
# N00-N07 profile table — must match docs/NETWORK_TEST_MATRIX.md exactly.
# Conformance is asserted by crates/nearrtc-netlab/tests/netem_profiles.rs,
# which parses this table as text and compares it with the matrix document
# row by row.
#
# Columns: ID|RTT_MS|JITTER_MS|LOSS|RATE_MBPS|PURPOSE
# RTT_MS is the round-trip target: netem-apply.sh sends roughly half of it
# per direction and verify-rtt.sh checks the measured round trip against
# the full value.
# ---------------------------------------------------------------------------
nearrtc_profile_table() {
	cat <<'NEARRTC_PROFILE_TABLE'
ID|RTT_MS|JITTER_MS|LOSS|RATE_MBPS|PURPOSE
N00|20|0|0|100|clean
N01|50|10|1|35|ordinary
N02|100|20|5|35|moderate
N03|200|50|15|8|severe
N04|400|100|20|8|extreme
N05|50->400|variable|0->20|35->8|step change
N06|200|50|burst|8|burst loss
N07|asymmetric|asymmetric|asymmetric|asymmetric|uplink/downlink mismatch
NEARRTC_PROFILE_TABLE
}

# The table row for one profile id (N00..N07), or nothing if unknown.
nearrtc_profile_row() {
	local id=${1:-}
	if [[ ! $id =~ ^N0[0-7]$ ]]; then
		nearrtc_die "unknown profile '$id' (expected N00..N07, see docs/NETWORK_TEST_MATRIX.md)"
	fi
	nearrtc_profile_table | grep "^${id}|" || true
}
