# Rattle track status

Honest snapshot, updated 2026-12-22. The pinned Rattle compiler was built
from source on this host. Nothing has been proven with Rattle yet.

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
- **Rattle compiler build** (`docs/ISSUES.md` item 22) — `./bootstrap.sh`
  of the pinned tree finished on this host on 2026-12-22. Stages 4 and 5
  matched byte for byte. `build/rattle --help` ran. Details are in
  [UPSTREAM.md](UPSTREAM.md). The compiler binary is not vendored here.
- **Track README** — [README.md](README.md) points at all of the above and
  states that Rattle is not a production dependency and is not required to
  build the Rust workspace.

## Not attempted

- **No proof has been produced.** Nothing about `nearrtc-scheduler` is
  verified. The Rust tests, fuzzing, and benchmarks are the only executable
  evidence of its behaviour.
- **No Rattle port of the scheduler.** Porting or re-expressing the
  direct-first policy in a form Rattle could check has not started. The
  golden fixtures define what such a port would have to reproduce.
- **Bazel tests were not run.** Upstream's test suite needs Bazelisk
  installed as `bazel`. That is separate from producing `build/rattle`.

## Next step

The compiler exists. The next honest increment is a proof of one small pure
function (a candidate: `DirectFirstPolicy::select` over the fixture inputs)
against the fixtures in [fixtures/](fixtures/), after porting that function
into Rattle. Until that proof exists, the fixtures remain the scheduler's
golden test corpus.
