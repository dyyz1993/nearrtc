# Rattle proof assumptions and trusted computing base

What a hypothetical Rattle proof over NearRTC code would cover, what would
stay trusted anyway, and what it explicitly would not prove. This document
describes an intended analysis; nothing here has been carried out yet (see
[STATUS.md](STATUS.md)).

Rattle (<https://github.com/anthropics/rattle>, pinned in
[UPSTREAM.md](UPSTREAM.md)) proves properties of Rust programs at the MIR
level and emits machine code through a verified backend. That determines the
shape of every claim below.

## What a Rattle proof covers

- **MIR semantics of proven functions.** The proof is relative to Rattle's
  model of Rust MIR, not to the English Rust reference or to the behaviour of
  any particular released `rustc`.
- **The verified backend's output for those functions.** Machine code from
  the verified backend is covered; machine code from any other backend
  (`rustc`'s own codegen, LLVM) is not.
- **Only the functions submitted for verification.** Unproven functions in
  the same crate, dependencies, `unsafe` blocks, FFI and inline assembly are
  outside every proof. (The NearRTC workspace is `#![forbid(unsafe_code)]`,
  which removes one hole but creates no guarantee.)
- **The stated functional property**, e.g. "the scheduler's `select` returns
  the same decision the golden fixtures describe". Nothing is proven about
  properties nobody wrote down, and panic-freedom or termination are separate
  properties that would each need their own proof.

## What stays trusted (the trusted computing base)

A proof is only as strong as the things it assumes. These are trusted, not
verified:

- **The frontend.** Whatever lowers NearRTC source into the MIR Rattle sees
  (an upstream Rust compiler or Rattle's own frontend). A mistranslation here
  invalidates the proof while every proof check still passes.
- **The AnTT checker itself.** The component that accepts or rejects proof
  terms is trusted. A soundness bug in the checker lets bad code through with
  a valid-looking certificate. Upstream states Rattle is not security
  audited, so the checker is currently an unaudited trust anchor.
- **The x86 machine model.** The claim "this machine code implements this
  function" is relative to a model of the x86-64 instruction set. Divergence
  between the model and real silicon (undefined behaviour, microarchitectural
  quirks, CPU errata) is out of scope of the proof.
- **The Linux/ABI model.** Calling conventions, memory layout, libc
  behaviour and syscall semantics as modelled — not as Linux actually behaves
  on this kernel build.
- **The build machine and toolchain.** The proof attaches to artifacts built
  from the verified sources by the verified toolchain. A different compiler
  version, a poisoned toolchain, or a non-reproducible build breaks the link
  between "what was proven" and "what is running".

## What it explicitly does not prove

- **Syscalls and kernel behaviour.** Anything past the syscall boundary
  (socket state, timer accuracy, scheduling of the process itself) is
  unverified.
- **External libraries.** No dependency, system library, or dynamically
  loaded component is covered. (The NearRTC scheduler core currently has zero
  external dependencies, which keeps this hole small but not empty: libc and
  the OS are still outside.)
- **Cryptography.** No proof of any cipher, hash, key agreement, or randomness
  source. Rattle says nothing about the soundness of cryptographic
  constructions or their constant-time behaviour.
- **Codecs.** Audio/video encoding and decoding, jitter buffers, and media
  adaptation logic are out of scope.
- **Network behaviour.** RTT, loss, jitter and bandwidth values feeding the
  scheduler are *inputs*; a proof covers the decision given the inputs, never
  that the inputs are true of the network.
- **The specification.** Proofs check code against a spec. If the spec says
  the wrong thing (e.g. a golden fixture encodes a bad policy decision), the
  proof happily certifies the wrong thing.

## Consequence for NearRTC

Even a completed Rattle proof of the scheduler would not make
`nearrtc-scheduler` "verified" in an unqualified sense. It would give: a
checked argument that the pure decision logic implements its documented
specification, compiled by a verified backend. It would not remove the need
for the fixture tests, fuzzing, benchmarks, or review of everything outside
the proof boundary. The golden fixtures in [fixtures/](fixtures/) are the
specification artefact such a proof would be checked against; the Rust test
suite remains the executable reference.
