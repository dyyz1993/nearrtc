# NearRTC Adaptive Policy and Zero-Wait Model

## Decision

NearRTC does not need a 3D algorithm or a 3D renderer to make transport decisions. The transport controller is a numerical model. A 2D dashboard, SVG chart or 3D scene can display its state, but the packet path only consumes numbers and deadlines.

The production entry point is `nearrtc_scheduler::AdaptivePolicy::decide`. `AdaptiveController::decide_at` adds fast downgrade and a recovery dwell window for slow upgrade. Both are deterministic for identical inputs and do not wait for an expired video packet.

## Inputs

- Network environment: home WiFi, hotspot, real LAN, overlay LAN, WiFi P2P, WiFi relay or cellular relay.
- Measured capacity and the user hard budget.
- Packet-loss fraction plus an observation window.
- RTT, jitter and burst/correlation score.
- Provider evidence from probes. The ISP name is metadata, not a hard-coded quality verdict.
- User preference: automatic, original, 2K, 1080p or 720p.
- Number of paths that are actually independent.

## Statistical model

### Loss confidence

The controller uses the 95% Wilson upper confidence bound for the observed loss rate. A short sample therefore cannot incorrectly convince the controller that the link is clean.

```text
p_upper = WilsonUpperBound(lost_packets, total_packets, z=1.96)
```

The live implementation should feed this estimate with an EWMA of recent windows. EWMA smooths random noise while the Wilson bound protects against optimistic short samples.

### FEC allocation

The FEC ratio is piecewise by the conservative loss estimate and is then adjusted for burstiness and relay cost. It is capped at 240% to keep a runaway network from amplifying congestion forever.

```text
fec = loss_band(p_upper) + 0.45 * burstiness
if relay: fec += 0.12
```

If independent paths are enabled, the path loss is modeled as `loss^path_count`. The scheduler does not apply this benefit when paths share a bottleneck.

### Frame recovery probability

The report estimates the probability that a coded block loses more packets than its repair budget using the binomial tail. This is a model for independent packet loss. It is not a guarantee under correlated bursts, queue overflow or a disconnected path.

```text
frame_failure = P(losses > repair_packets)
```

### Capacity and quality

The usable capacity is bounded by both the measured link and the user budget.

```text
effective_capacity = min(measured_capacity * environment_safe_utilization,
                         user_budget)
```

The selection order is:

1. Keep the preferred resolution when its total bitrate meets the deadline budget.
2. Keep the resolution and use 30 FPS when 60 FPS does not fit.
3. Move to the next lower resolution when the preferred tier cannot meet the deadline.
4. Preserve the 30 FPS floor where the physical link allows it.
5. Drop expired frames instead of waiting for old frames to be repaired.

Total bitrate includes video, FEC and a 5% protocol/control allowance. Relay environments have lower initial utilization factors because relay traffic consumes additional capacity.

## Zero-Wait behavior

The controller always returns `zero_wait = true`. The media pipeline should implement this as:

- Every frame has a display deadline.
- NACK or FEC recovery is attempted only while the packet can arrive before that deadline.
- A stale frame is discarded rather than blocking a newer frame.
- Input events use a prioritized control channel and can use local cursor prediction.
- A damaged region can be repaired asynchronously by a later keyframe or a local refresh.

This is the difference between preserving continuity and preserving every historical packet.

## 3D question

3D is optional presentation. It is useful for a topology view with animated paths, a bandwidth budget volume or a multi-axis exploration UI. It does not make the algorithm more accurate. The critical parts are:

- confidence intervals and smoothing
- a loss/burst model
- an explicit bandwidth budget
- deadline-aware scheduling
- hysteresis for fast downgrade and slow recovery
- a temporal recovery dwell window
- tests against real packet traces

A polished 3D dashboard without these measurements would be a visualization of assumptions. The Rust module and the network-lab report are the correctness layer. A later 3D view can consume their JSON metrics.

## Test boundary

`network-lab/scripts/run_adaptive_matrix.py` runs a real UDP loop through a deterministic user-space impairment proxy that can inject delay, jitter, loss, bursts, capacity caps, reordering and short outages. It measures observed loss, one-way delay, estimated RTT and jitter for all seven requested link classes under a 20% loss and 200ms RTT target.

It does not claim to be a physical WiFi, carrier, LAN radio or cellular measurement. Physical validation requires running the same test on the corresponding hardware or an isolated Linux namespace with `tc netem` privileges. The generated report labels this distinction explicitly.

