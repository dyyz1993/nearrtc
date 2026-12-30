#!/usr/bin/env bash
# Usage: bash network-lab/video/run_motion.sh "$work" "$work/motion"
# Start in the project root, with the video environment activated and in.yuv ready.
set -euo pipefail
work=$(realpath "${1:?work directory containing tail/ and in.yuv}")
out=$(realpath -m "${2:?new output directory}")
cargo build --release --locked --manifest-path crates/Cargo.toml --bin neartc-video
cd "$(dirname "$0")"
mkdir "$out"
mkdir "$out"/{rounds,live}
clips="$out/clips"
python -B quality.py "$work/in.yuv" "$clips"
python -B motion.py "$work/in.yuv" "$clips"
python -B -c 'from quality import prepare; from pathlib import Path; import sys; prepare(Path(sys.argv[1]),Path(sys.argv[2]),12,60,rapid=True)' "$work/in.yuv" "$clips"
python -B score_motion.py "$out" --clips "$clips"

measure_video() {
  local path="$out/$1" side="$2"
  shift 2
  echo "Measuring $path"
  python -B qhd.py "$work/tail" "$clips" "$path.json" --kind "$side" --view paced "$@" >"$path.log" 2>&1
}

for n in 1 2 3; do
  order=(near tail)
  if [[ $n == 2 ]]; then order=(tail near); fi
  for side in "${order[@]}"; do
    measure_video "rounds/steady${n}_$side" "$side"
  done
  measure_video "rounds/fec${n}_near" near --protect
  for mode in loss rapid; do
    for side in "${order[@]}"; do
      extra=()
      if [[ $mode == rapid ]]; then extra+=(--rapid); fi
      if [[ $side == near ]]; then extra+=(--protect); fi
      measure_video "rounds/${mode}${n}_$side" "$side" --network loss --capacity 18 --mbps 12 --probe --seed "$((40+n))" "${extra[@]}"
    done
  done
done
for side in tail near; do
  measure_video "rounds/satellite_$side" "$side" --network satellite --mbps 6
done
for mode in stairs crush; do
  measure_video "rounds/${mode}_near" near --network "$mode" --adaptive
  measure_video "rounds/${mode}_tail" tail --network "$mode" --follow "$out/rounds/${mode}_near.json"
  measure_video "live/$mode" near --network "$mode" --adaptive --live "$work/in.yuv"
done
measure_video live/loss near --network loss --adaptive --live "$work/in.yuv" --protect
for n in 1 2 3; do
  measure_video "live/steady$n" near --adaptive --live "$work/in.yuv" --protect
  measure_video "live/reserve$n" near --adaptive --live "$work/in.yuv" --protect --reserve
done
python -B score_motion.py "$out"
