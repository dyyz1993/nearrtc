#!/usr/bin/env bash
# check-host.sh — read-only host sanity check for the nearrtc- network lab.
#
# Verifies the tools the lab scripts need (iproute2, iputils, Rust) and
# prints versions. It changes nothing, so it is safe to run anywhere:
# as non-root, inside a namespace, or before the lab exists.
set -euo pipefail
command -v ip >/dev/null || { echo "missing iproute2 (ip)"; exit 1; }
command -v tc >/dev/null || { echo "missing iproute2 (tc)"; exit 1; }
command -v ping >/dev/null || { echo "missing iputils-ping (ping)"; exit 1; }
command -v cargo >/dev/null || { echo "missing Rust/Cargo"; exit 1; }
echo "kernel: $(uname -sr)"
echo "arch: $(uname -m)"
echo "ip: $(ip -V)"
echo "tc: $(tc -V)"
echo "ping: $(ping -V 2>&1 | head -1)"
echo "cargo: $(cargo --version)"
[[ "$(uname -m)" == "x86_64" ]] || echo "WARNING: V0.1 target is Linux x86-64"

if [[ $EUID -ne 0 ]]; then
	echo "note: not root — netns-up.sh / netem-apply.sh / verify-rtt.sh refuse"
	echo "      non-root runs; dry runs still work without root:"
	echo "        network-lab/scripts/lab.sh --print all N00"
fi

# `ip netns add` needs a shared-mount environment; a missing /run/netns
# mountpoint is the usual symptom that it will fail.
if [[ ! -d /run/netns && ! -d /var/run/netns ]]; then
	echo "WARNING: /run/netns missing — 'ip netns add' may fail here (run in a real mount namespace/VM)"
fi
