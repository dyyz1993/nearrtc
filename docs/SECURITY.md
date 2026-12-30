# Security notes

Security posture of the lab tooling: the simulator, the fixture/manifest
readers, the `events.jsonl` stream and the report/bench generators. This
is the **metadata plane** — configuration, bookkeeping and recorded
observations. It does not describe a deployed WebRTC endpoint; see
"Explicitly not covered" for the boundary.

## Trust model

| Input | Trust | Why |
| --- | --- | --- |
| Relay infrastructure (paths, addresses, reachability metadata a lab run records about relays) | **Untrusted** | A relay is another machine's process. Anything it reports — labels, paths, timing, configuration echoes — is attacker-shapeable data that the lab re-reads from disk. |
| Fixture files (`network-lab/scenarios/*.json`) | **Untrusted** | Scenarios come from repos, downloads and other people's branches. They are parsed like any foreign file, never trusted because they live in this repository. |
| Recorded events (`events.jsonl`) | **Untrusted** | A run log is data, not code. Replay, stats and report generation re-parse it with the same strictness as fixture loading. |
| Locally generated artifacts (`manifest.json`, `summary.json`, `bench.json`) | Trusted as *input*, parsed as *untrusted* | They are written by this tool from validated values, but they sit on a filesystem that can be edited, so re-reading them applies the same parser limits. Nothing is special-cased by filename. |
| The compiled binary and its embedded constants | Trusted | Limits and validation rules ship in the binary and cannot be raised by input. |

Every structured read goes through one choke point:
`crates/nearrtc-netlab/src/json.rs` (`parse` / `parse_bytes`). Fixture
loading, manifest reading, the event stream, replay filters, report and
bench inputs all use it, so hardening it once hardens every reader.
The module is `#![forbid(unsafe_code)]`, as is the whole workspace.

## Replay, duplicate and ordering threats

Metadata attacks try to make old observations look new, duplicates look
like volume, or reordered events look like a different run.

Where sequencing and dedup apply:

- **Event stream ingest** — `JsonlReader` (and the replay path built on
  it) enforces strictly increasing `seq` and non-decreasing `t_ms` across
  the file. A replayed line (same or lower `seq`) fails with
  `SeqNotIncreasing`; a time-travelling line fails with
  `TimeWentBackwards`. Duplicates are therefore rejected at ingest, not
  silently merged. Blank lines and non-object lines are errors, never
  skipped.
- **Simulated data path** — the reliability layer in
  `crates/nearrtc-core/src/reliability.rs` stamps outgoing packets with a
  monotonically increasing sequence number (`SendSequencer`) and receives
  into a bounded `RecvBuffer`: duplicates are dropped and counted, packets
  beyond the reorder window are rejected, and the buffer gives up on
  blocking gaps instead of growing without bound.
- **What metadata dedup does not do** — there is no cross-file identity:
  two `events.jsonl` files from different runs can describe the same
  session. Consumers that aggregate (`stats`, `bench`) treat each input
  document as its own scope; joining runs is an explicit operator action,
  not an automatic merge.

## Resource exhaustion

All limits live as public constants in
`crates/nearrtc-netlab/src/json.rs` and cannot be raised by input:

| Constant | Value | Bound |
| --- | --- | --- |
| `MAX_INPUT_BYTES` | 4 MiB | Total input size; checked before any parse work or allocation |
| `MAX_DEPTH` | 32 | Nesting depth; bounds recursion depth, so parser stack use is constant-bounded |
| `MAX_STRING_BYTES` | 64 KiB | Decoded length of any single string, keys included |
| `MAX_CONTAINER_ENTRIES` | 4096 | Entries in any one array or object |
| `MAX_TOTAL_VALUES` | 262 144 | Total values in one document, root included |

Design points:

- **Rejection before parsing.** `parse_bytes` checks the size cap and
  UTF-8 validity before touching the document, so an oversized or
  non-UTF-8 payload costs one scan, not a parse tree. The fuzz suite
  asserts the size gate wins over every later error.
- **Bounded allocation.** Worst-case memory is a few multiples of the
  input cap: strings cannot expand past their raw byte length (escape
  sequences only shrink), and containers are bounded both per-container
  and in total.
- **No quadratic blow-ups.** Duplicate object keys are rejected with an
  `O(n log n)` sort-based check, so a wide flat object cannot turn the
  parser into a pairwise comparison loop.
- **Typed errors with offsets.** Every limit maps to its own
  `JsonErrorKind` variant carrying a byte offset inside the input, so
  callers can distinguish "too big" from "malformed" without string
  matching.
- **Headroom, not tightness.** The largest document the lab itself
  produces — the full 240-cell `bench.json` — measures 873 031 bytes and
  fewer than 100 000 values; the caps leave roughly 4× size headroom and
  ~3× value headroom, and the test suite round-trips that document
  through the parser so cap drift fails CI.
- **Known gap — pre-parse buffering.** File- and line-loading helpers
  (e.g. `BufRead::read_line` in the events reader, whole-file reads in
  the loaders) buffer a full line or file into memory *before* the parser
  sees it. A hostile file with one enormous line can therefore cause an
  allocation larger than `MAX_INPUT_BYTES` before the cap rejects it.
  Closing this needs bounded reads in the loaders; until then, only feed
  the lab files from sources you already trust to not be absurdly large.

## Explicitly not covered yet

- **Authentication** — nothing authenticates peers, relays or the
  provenance of fixture/event files. Whoever can write a file the lab
  reads controls its content, within the limits above.
- **Encryption** — metadata is written in plaintext JSON; there is no
  at-rest or in-transit confidentiality.
- **Replay protection on the wire** — sequence numbers exist to make the
  simulated data path deterministic and to validate stream ordering; they
  are not a wire protocol with nonces, MACs or anti-replay windows against
  a network adversary.
- **Codec/media parsing** — SDP, DTLS, SRTP, RTP payloads and browser
  interop surfaces are out of scope entirely; the lab simulates and
  records, it does not terminate media.
- **Network-facing DoS** — the metadata tools do not open sockets. The
  separate video experiment uses UDP endpoints on trusted networks. It
  checks per-direction, per-path HMACs and a 128-packet replay window
  before fragment reassembly, then AES-GCM on complete access units. Packet
  headers, sizes and timing are visible. Peer changes require authenticated
  return reachability. Packet floods can still exhaust host resources.
  Never expose these endpoints to untrusted networks. Use a fresh session
  key for every run, including restarts. See [roaming](../network-lab/video/ROAMING.md).
  The optional [restart supervisor](../network-lab/video/RESUMPTION.md)
  keeps a separate pairing secret across restarts of the authorized pair.
  It authenticates directory exchanges, derives a new traffic key for
  each epoch and requires a trusted directory. Addresses and timings are
  visible. Deploy only in an isolated private test network.

## Dependency and license inventory

The Rust video transport uses socket2 to size UDP receive queues. Cargo
locks its Unix dependency libc and Windows dependencies windows-sys and
windows-link (MIT OR Apache-2.0). The transport uses ring 0.17.14
(Apache-2.0 AND ISC) for HKDF, HMAC and system randomness. See Cargo.lock
for platform-specific and build dependencies. The Python video lab dependencies are
listed separately in `network-lab/video/requirements.txt`.
The EU240 simulation additionally uses the optional Python package zfec
1.6.0.0 (GPL-2+). It is outside the Rust build and live transport.

| Package | Version | License | Dependencies |
| --- | --- | --- | --- |
| `nearrtc-core` | 0.1.0 | Apache-2.0 | none |
| `nearrtc-netlab` | 0.1.0 | Apache-2.0 | `nearrtc-core`, `nearrtc-scheduler`, `socket2`, `ring` |
| `nearrtc-scheduler` | 0.1.0 | Apache-2.0 | `nearrtc-core` (path dep, this workspace) |

All three inherit the workspace license (`Apache-2.0` in
`crates/Cargo.toml`). CI runs every build with `--locked`, so any added
dependency changes `Cargo.lock` in a reviewable commit.
