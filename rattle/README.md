# Rattle verification track

Exploration only. **Rattle is not a production dependency of NearRTC and is
not required to build the Rust workspace.** Nothing in `crates/` depends on
anything in this directory; `cargo test --workspace` passes with or without
it.

Isolated from the Rust production workspace.

1. Pin exact upstream Rattle commit and license — [UPSTREAM.md](UPSTREAM.md).
2. Verify compiler build and CPU feature requirements on Linux x86-64 —
   the pinned compiler built on this host, see [STATUS.md](STATUS.md) and
   [UPSTREAM.md](UPSTREAM.md).
3. Port pure deterministic logic first (scheduler/state machine) — not
   attempted yet.
4. Share golden input/output fixtures with Rust — [fixtures/](fixtures/),
   backed by `crates/nearrtc-scheduler/tests/rattle_golden.rs`.
5. Record proof assumptions and trusted computing base —
   [ASSUMPTIONS.md](ASSUMPTIONS.md).

Upstream Rattle (<https://github.com/anthropics/rattle>, pinned in
[UPSTREAM.md](UPSTREAM.md)) describes itself as a research preview: not
maintained, not accepting contributions, not security audited. Treat every
claim here accordingly.

A proof over Rattle source/IR does not automatically prove Linux syscalls,
external libraries, cryptography, codecs, network behavior, or every compiler
backend. See [ASSUMPTIONS.md](ASSUMPTIONS.md) for the full boundary.

Current status: [STATUS.md](STATUS.md).
