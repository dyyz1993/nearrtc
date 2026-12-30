#!/usr/bin/env bash
# Start at the repository root after the 1440p source step in README.md.
set -euo pipefail
work=$(realpath "${1:?work directory with tail and in.yuv}")
out=$(realpath -m "${2:?new output directory}")
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
cd "$(dirname "$0")"
mkdir "$out"
python -B focus_source.py "$work/in.yuv" "$out/desk.i420"
python -B focus_bench.py "$work/tail" "$out/desk.i420" "$out/trials"
python -B focus_bench.py "$work/tail" "$out/desk.i420" "$out/long" --rates 500 1000 --rounds 2 --long-gop
for series in trials long; do
  python -B score_focus.py "$out/$series" --source "$out/desk.i420"
done
python -B focus_report.py "$out" "$out/index.html"
python -B focus_report.py "$out" "$out/comparison.html" --embed
