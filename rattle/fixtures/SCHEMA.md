# Golden scheduler fixtures — schema

These fixtures are the shared contract between the Rust reference
implementation and any future Rattle-ported scheduler model. The Rust side is
executable: `crates/nearrtc-scheduler/tests/rattle_golden.rs` reads every
`*.json` in this directory and fails if `nearrtc-scheduler` does not produce
the documented decision. A Rattle proof (or a Rattle port) would be checked
against the same files.

## What the fixtures decide

Each case is one call to `DirectFirstPolicy::select` in
`nearrtc-scheduler`, i.e. the direct-first baseline policy of
`crates/nearrtc-scheduler/src/policy.rs`, evaluated with:

- `HealthConfig::default()` (`stale_after_ms: 5000`, `min_dwell_ms: 1000`,
  `degraded_rtt_p95_ms: 300`, `degraded_loss_ppm: 20000`,
  `failed_loss_ppm: 200000`),
- a fresh, empty `HealthTracker` (no registrations, nothing disabled),
- `now_ms` taken from the case.

`replicas` is always empty in this slice: the baseline policy does no
striping or duplication.

## File format

One JSON object per file. The JSON subset used is deliberately tiny: objects,
arrays, strings, non-negative integers, `null`. No floats, booleans, escape
sequences or duplicate keys; keys are matched exactly.

```jsonc
{
  "case_id": "unique_snake_case_name",
  "description": "one line, human readable",
  "traffic_class": "control" | "audio" | "video_key" | "video_delta" | "bulk",
  "now_ms": 6000,                      // non-negative integer
  "paths": [ { /* PathMetrics subset, see below */ } ],
  "expected": {                        // null means: select() returns None
    "primary": 2,                      // path id
    "replicas": [],                    // path ids, always [] today
    "reason": "direct_unavailable_relay_fallback"
  }
}
```

`reason` uses the stable snake_case identifiers produced by
`nearrtc_scheduler::ReasonCode::as_str` (scheduling subset:
`healthy_direct_preferred`, `direct_unavailable_relay_fallback`,
`degraded_direct_selected`, `degraded_relay_selected`, `no_usable_path`).

## Path object

Mirrors `nearrtc_core::PathMetrics`, serialized with lowercase snake_case.
`id`, `kind`, `state` are required; every other key is optional and omitted
or `null` when the metric is unknown:

| JSON key | Rust field | Values |
| --- | --- | --- |
| `id` | `id.0` | integer, 0–65535 |
| `kind` | `kind` | `direct`, `relay` |
| `state` | `state` | `probing`, `healthy`, `degraded`, `failed`, `draining` |
| `rtt_p50_ms` | `rtt_p50_ms` | integer or null |
| `rtt_p95_ms` | `rtt_p95_ms` | integer or null |
| `jitter_p95_ms` | `jitter_p95_ms` | integer or null |
| `loss_ppm` | `loss_ppm` | integer or null |
| `reorder_rate_ppm` | `reorder_rate_ppm` | integer or null |
| `estimated_rate_bps` | `estimated_rate_bps` | integer or null |
| `send_queue_bytes` | `send_queue_bytes` | integer, default 0 |
| `last_ack_age_ms` | `last_ack_age_ms` | integer or null |
| `shared_bottleneck_group` | `shared_bottleneck_group` | integer or null |
| `sample_ts_ms` | `sample_ts_ms` | integer or null; `null` means "unknown", never "stale" |
| `confidence` | `confidence` | must be `null`/omitted; not representable in this subset |

`confidence` is excluded from the fixture subset because the decision policy
does not read it; if it ever does, the schema gains `"low" | "medium" |
"high"` and the test mapping changes in lockstep.
