# Latest repair A/B: four runtime switches

[Findings that motivate it](../VIDEO_LATEST_STALLS_ZH.md) · [Round one](../VIDEO_ROUND1_ZH.md) · 2026-12-30

## Goal

Test, one variable at a time, whether the repair path can shorten Latest's decoder stalls
on the single-host `settle_bench.py` harness (500 kbps, 240.7 ms RTT, 1 % loss, two 120 ms
blackouts, seeds 103 and 109–112) without leaving TailRemote's ±10 % traffic band.

## Switches (environment variables, read once at worker start, all default off)

| Arm | Variable | Change | Hypothesis |
|---|---|---|---|
| `predict` | `NEARRTC_LAB_PREDICT=1` | `path.rs` prediction loop: drop the `!self.delayed()` gate so Latest also sends the speculative four-record request after 45 ms of silence | detection falls from ~93–123 ms to ~45–55 ms per stall |
| `one_id` | `NEARRTC_LAB_ONE_ID=1` | `neartc-video.rs` `missing()`: delayed mode waits for one later record instead of two before the selective request | ~33 ms earlier selective request |
| `check6` | `NEARRTC_LAB_CHECK_DELAY=6` | `diagonal.rs` `Sender::push`: emit the pair check when the deque holds 6 records instead of 8 (pairing stays four apart) | a lost record is repaired by its check at slot +6 instead of +8; costs the any-alignment four-slot blackout guarantee for one alignment |
| `parallel` | `NEARRTC_LAB_PARALLEL=1` | `neartc-video.rs` / `replay.rs`: when a second hole beyond the five-record mask is already proven by a later complete record, request it immediately, bypassing the 155 ms request spacing (the `pending` guard still applies) | two nearby losses repair in one round trip instead of two (~700 ms → ~400 ms) |
| `combo` | all of the above | — | not a single-variable arm; shows the ceiling |

`check_delay` is clamped to 5..=8; the default 8 keeps `four_slot_blackout_at_any_alignment_keeps_every_reference` true.

## Run matrix

One machine, one build, one 4K capture. For each seed, run the six arms in a rotated
order (so drift does not favour one arm), `--modes latest` only, each into
`trials/<arm>/`. The Replay and TailRemote controls from the same session are copied
next to each arm only if `score_replay.py --latest` is wanted.

## Metrics

Per arm, from the trial JSON with `analyze_gaps.py`: presentation gaps ≥200 / 300 / 400 ms
per run, longest gap, NACK count, trimmed frames, detect / NACK-transit / repair-transit
segments, forward and total kbps (must stay within ±10 % of TailRemote), changed frames,
oldest displayed picture. The handoff's acceptance rule stays: a run that leaves the
traffic band is reported but not counted as matched.

## Output

A results page under `docs/` with the arm table and the per-run attribution, plus the
raw JSON in the ledger. A switch that wins becomes a follow-up PR with a proper CLI
option; the lab variables are removed or kept documented as experiment knobs.
