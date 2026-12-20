#!/usr/bin/env bash
set -euo pipefail
command -v ip >/dev/null || { echo "missing iproute2 (ip)"; exit 1; }
command -v tc >/dev/null || { echo "missing iproute2 (tc)"; exit 1; }
command -v cargo >/dev/null || { echo "missing Rust/Cargo"; exit 1; }
echo "kernel: $(uname -sr)"
echo "arch: $(uname -m)"
echo "tc: $(tc -V)"
echo "cargo: $(cargo --version)"
[[ "$(uname -m)" == "x86_64" ]] || echo "WARNING: V0.1 target is Linux x86-64"
