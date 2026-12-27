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

## Relay authentication model

Relay use is gated by a lease, not by the network. The state machine is
`RelayAuth` in `crates/nearrtc-core/src/relay.rs`; `RelayGate`
(`crates/nearrtc-scheduler/src/relay_gate.rs`) holds one lease per relay
path and removes non-live relays from the candidate set before
`DirectFirstPolicy` ranks what is left, so a relay with dead credentials
can never be selected and cannot influence the ranking of the others.
Direct paths are never gated.

Deliberate boundary: the crates validate lease state only — expiry
comparisons against an injected `now_ms`, monotonic-clock checks, and
state transitions. No key material, HMAC, nonce or crypto lives in
`crates/`; credentials are minted outside the workspace (coturn, the
browser and the `openssl` CLI in the lab). The lab counterpart is
`network-lab/turn/relay-auth.sh`, which proves end to end that coturn's
TURN REST API credentials (username = expiry, password =
`base64(HMAC-SHA1(secret, username))`) are enforced: a valid credential
opens a relay DataChannel, while a 401'd username, an expired timestamp and
a tampered password each fail ICE within the 8 s budget, with the server's
own log recording the 401s. A lease that expires is excluded immediately
even before the machine is polled again, so an unticked clock cannot keep
a dead relay eligible.

What this model does not claim: it cannot detect a replayed-but-unexpired
credential, it does not authenticate peers to each other, and the lease
state is only as honest as the process feeding `authenticate`/`reject`
into it.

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

- **Peer and file-provenance authentication** — relay *leases* are now
  modeled (see "Relay authentication model"), but nothing authenticates
  peers to each other, and nothing authenticates the provenance of
  fixture/event files. Whoever can write a file the lab reads controls its
  content, within the limits above. The lab's TURN shared secret is a
  local test value; the browser-to-relay hop is authenticated but the
  metadata plane still trusts its filesystem inputs.
- **Encryption** — metadata is written in plaintext JSON; there is no
  at-rest or in-transit confidentiality.
- **Replay protection on the wire** — sequence numbers exist to make the
  simulated data path deterministic and to validate stream ordering; they
  are not a wire protocol with nonces, MACs or anti-replay windows against
  a network adversary.
- **Codec/media parsing** — SDP, DTLS, SRTP, RTP payloads and browser
  interop surfaces are out of scope entirely; the lab simulates and
  records, it does not terminate media.
- **Network-facing DoS** — the lab does not open sockets; flooding
  defenses of any relay or endpoint are their own systems' concern.

## Dependency and license inventory

`crates/Cargo.lock` contains exactly three packages — the workspace
crates — and no third-party code, transitively or otherwise. There are
currently **no third-party runtime dependencies**, no third-party
dev-dependencies, and no third-party build scripts. The fuzz suite adds
none either (its generator is a hand-rolled xorshift64*).

| Package | Version | License | Dependencies |
| --- | --- | --- | --- |
| `nearrtc-core` | 0.1.0 | Apache-2.0 | none |
| `nearrtc-netlab` | 0.1.0 | Apache-2.0 | `nearrtc-core`, `nearrtc-scheduler` (path deps, this workspace) |
| `nearrtc-scheduler` | 0.1.0 | Apache-2.0 | `nearrtc-core` (path dep, this workspace) |

All three inherit the workspace license (`Apache-2.0` in
`crates/Cargo.toml`). CI runs every build with `--locked`, so any added
dependency changes `Cargo.lock` in a reviewable commit.
