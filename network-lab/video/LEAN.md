# Low-bandwidth desktop mode

[Bounded idle traffic](ECO.md) ·
[Per-run results](lean-results.csv) · [Setup and definitions](SETTLE.md)

## Use

Rebuild `neartc-video` at both ends. In the [desktop example](FOCUS.md#run)
use `--desktop-i420 --desktop-lean --desktop-kbps 300` for the 500 kbps
experiment. The new option implies active idle refinement, a long GOP and
balanced protection. Both peers must understand the new fragment layout.
This lab does not negotiate capabilities. Use the previous settings with
older peers. The default path remains unchanged.

The 300 kbps fixed video budget reserves space for transport and repair.
Omitting the pinned rate uses the existing delivery ladder, whose choices
were not tested in these fixed-budget runs. Balanced protection stays on
while this option is enabled. Only video budgets under 375 kbps use the
new H.264 profile. The 1 Mbps regression check uses the earlier settings
with 550 kbps video and light protection.

## What changed

* Use x264 Main profile, CABAC, superfast, subme 2 and a half-second VBV.
  Disable spatial adaptive quantization. The low-rate filter caps mosaic
  cells at 64 pixels instead of 96. There is no tiling, decoder-side mask
  or bitrate map. The original idle-refinement timer and motion detector
  still apply. This does not validate hardware support or costs on macOS.
* Split each encrypted access unit into nearly equal fragments. For a small
  frame, minimize the sum of one padded repair fragment and all packet
  headers over up to five data fragments. A 960-byte frame now uses three
  320-byte data pieces and one 320-byte recovery piece, costing 1604 bytes
  instead of 2082 including the 81 bytes per datagram. More packets can
  mean more losses. No incomplete access units go to the decoder.
* Bit 30 of the authenticated shard index signals this layout. Bit 31 still
  marks parity. Both sides derive the stride from frame length. A refresh
  or path recovery signal boosts protection from one to two parity pieces
  for the next eight frames with three to seven data fragments. Larger
  frames keep both parity pieces per group. This is reactive redundancy,
  not a direct measurement of the loss percentage.

## Reproduce

Use the fixture, two local endpoints, pinned TailRemote checkout and coturn
from [SETTLE](SETTLE.md). From the repository root in the video environment:

```bash
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
cd network-lab/video
dest="$work/lean"
src="$work/focus/desk.i420"
python -B settle_bench.py "$work/tail" "$src" "$dest/rounds" --rates 500 --rounds 4 --modes lean tail
python -B settle_bench.py "$work/tail" "$src" "$dest/rounds" --rates 500 --rounds 2 --modes settle
python -B settle_bench.py "$work/tail" "$src" "$dest/rounds" --rates 500 --rounds 2 --networks random --modes continuous
python -B score_settle.py "$dest/rounds" --csv "$dest/scores.csv"
python -B settle_report.py "$dest/rounds" "$dest/report.html"
```

The published 500 kbps data includes eight new NearRTC trials. For seeds
91 and 92 the TailRemote and previous NearRTC controls are the original
traces. For seeds 93 and 94 both primary variants were run afresh in
alternating order. Same source signature, loss windows and packet-loss
probability, different packet counts. The forward-link budget is shared
as an experimental condition. The stacks do not consume equal traffic.
Each 11-second trial contains just 3.5 seconds of moving samples.
The latency columns measure scheduled capture to Chromium presentation,
conditional on a displayed motion frame. P95 uses nearest rank. These
measurements do not include keyboard, pointer or physical display delay.

## 500 kbps results

| Range across four trials | NearRTC random | TailRemote random | NearRTC with cuts | TailRemote with cuts |
|---|---:|---:|---:|---:|
| Motion updates with visible change per second | 28.86–29.43 | 22.00–26.29 | 26.86–28.29 | 18.00–25.14 |
| Motion IDs displayed per second | 29.71–30.00 | 22.86–27.14 | 28.00–28.86 | 19.14–26.57 |
| Median delay in ms | 185–191 | 248–264 | 178–193 | 248–282 |
| P95 delay in ms | 352–385 | 331–365 | 294–344 | 365–514 |
| Forward kbps | 416–420 | 157–161 | 424–425 | 182–186 |

NearRTC led the six-repeat comparison in changed FPS in all eight pairs.
The motion threshold is a proxy and may count compression noise. No run
showed 30 substantial motion changes per second. Four random-loss trials
reached the code target in 702–935 ms. With both short cuts no trial
confirmed the code threshold for 200 ms by the cutoff. Neither variant
reached the foliage threshold in five seconds. Continuous TailRemote input
restored code in 1948–1995 ms in the two earlier random trials and had
slightly better left text SSIM at 379–381 kbps. The six-repeat strategy
spent much less bandwidth. Random-loss P95 was higher for NearRTC in each
pair despite lower median delay. Different video budgets, encoder choices
and protection strategies changed together. This experiment compares
complete configurations and cannot attribute the gains to one parameter.
