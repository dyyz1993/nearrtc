# Rattle track status

Honest snapshot, updated 2026-12-22. Items 21–24 of `docs/ISSUES.md` are
partially done; nothing has been proven with Rattle, and no Rattle compiler
build has been attempted.

## Done

- **Upstream pin and license** (`docs/ISSUES.md` item 21) —
  [UPSTREAM.md](UPSTREAM.md) records the exact commit
  (`3237c1496bb7566637d2bacf51c67d8c984d4e56`, `main`, 2026-12-22), the
  Apache-2.0 license, how both were verified, and the upstream warnings
  verbatim. No upstream code is vendored.
- **Proof assumptions and trusted computing base** (`docs/ISSUES.md`
  item 24) — [ASSUMPTIONS.md](ASSUMPTIONS.md) states what a Rattle proof
  would cover (MIR semantics, verified backend output), what stays trusted
  (frontend, AnTT checker, x86/Linux model, build machine), and what it does
  not prove (syscalls, external libraries, crypto, codecs, network
  behaviour).
- **Pure scheduler model, shared golden fixtures** (`docs/ISSUES.md`
  item 23, Rust side) — `rattle/fixtures/` holds three JSON cases plus
  [fixtures/SCHEMA.md](fixtures/SCHEMA.md); the Rust reference is pinned by
  `crates/nearrtc-scheduler/tests/rattle_golden.rs`, which reads every
  fixture and fails on divergence. The fixtures are shared and executable,
  not aspirational.
- **Track README** — [README.md](README.md) points at all of the above and
  states that Rattle is not a production dependency and is not required to
  build the Rust workspace.

## Blocked / not attempted

- **Rattle compiler build** (`docs/ISSUES.md` item 22) — probed on
  2026-12-22. The pinned commit `3237c1496bb7566637d2bacf51c67d8c984d4e56`
  was fetched. This host is x86-64 with AVX2, 4 cores and 15 GiB RAM.
  Upstream bootstrap asks for 32 GiB, about 10 GB of disk for a prebuilt
  flow, Bazel, and four to six hours. Bazel is not installed here, and a
  full bootstrap was not started. AnTT `cargo build` was started as the
  first bootstrap step; the compiler binary itself was not produced.
- **No proof has been produced.** Nothing about `nearrtc-scheduler` is
  verified. The Rust tests, fuzzing, and benchmarks are the only executable
  evidence of its behaviour.
- **No Rattle port of the scheduler.** Porting or re-expressing the
  direct-first policy in a form Rattle could check has not started. The
  golden fixtures define what such a port would have to reproduce.

## Next step

The smallest honest increment: build the pinned Rattle compiler on an
isolated machine, record the toolchain versions and CPU feature requirements
in [UPSTREAM.md](UPSTREAM.md), and turn `docs/ISSUES.md` item 22 from
blocked into done-or-infeasible. Only after a working compiler exists would
it make sense to attempt a proof of one small pure function (a candidate:
`DirectFirstPolicy::select` over the fixture inputs) against the fixtures in
[fixtures/](fixtures/).

If that build cannot be made to work, the right outcome is to close the
Rattle track as infeasible and keep the fixtures as the scheduler's golden
test corpus — they are useful to the Rust side regardless of Rattle.
