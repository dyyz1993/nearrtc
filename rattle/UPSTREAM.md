# Upstream Rattle pin

This file pins the exact upstream state the NearRTC Rattle proof-of-concept
track refers to. No upstream code is vendored into this repository; this is a
textual reference only.

## Pin

| Field | Value |
| --- | --- |
| Repository | <https://github.com/anthropics/rattle> |
| Branch | `main` |
| Commit | `3237c1496bb7566637d2bacf51c67d8c984d4e56` |
| License | Apache License 2.0 |
| Verified on | 2026-12-22 |

The upstream `main` branch may move at any time. Any claim in this directory
is scoped to the commit above; re-verify before relying on anything newer.

## How this was verified

1. The upstream repository was fetched at the commit above directly from
   GitHub.
2. The `LICENSE` file in that tree was read and identified as the Apache
   License 2.0 text.
3. The `README.md` in that tree was read for the project status statements
   quoted below.

The upstream tree was read out-of-tree and nothing from it was copied into
this repository. Verification has not been repeated since the date above.

## Compiler build on this host

`./bootstrap.sh` was run out-of-tree against the pinned commit on
2026-12-22, from 05:35 UTC to 09:51 UTC (about 4 hours 16 minutes). The
build tree stayed outside this repository.

| Field | Value |
| --- | --- |
| Host | x86-64 Linux, AVX2, 4 cores, 15 GiB RAM, no swap |
| Rust | `rustc 1.99.0-nightly (d453bdd8f 2026-08-14)`, target `x86_64-unknown-linux-musl` |
| Result | Stages 4 and 5 equal; `build/rattle` written |
| SHA-256 | `f33002fbf311d44a0c1d4df229dbcbed5bdb06e401a992fb12f615fdc35747e0` |
| Binary | 111869920 bytes; `build/rattle --help` printed the compiler usage |
| Peak RSS | AnTT about 6.7 GiB during stage 1; `rustc` about 4.9 GiB during the musl release build |
| Lowest MemAvailable | about 5.6 GiB |
| Build directory | 7.4 GiB |

Upstream's README asks for 32 GiB to bootstrap from source. This run
finished on 15 GiB. Bazel was not installed and the upstream test suite
was not run. The final executable is not covered by a theorem, which is
what the bootstrap script itself prints.

## Upstream status warnings (verbatim from the upstream README)

> research preview
>
> not maintained
>
> not accepting contributions
>
> not security audited

These are the upstream authors' own statements about their project, restated
as they appear in the README at the pinned commit. They are the reason Rattle
is treated in this repository as an exploration track and never as a
production dependency:

- a research preview makes no stability or correctness promises,
- an unmaintained project will not receive fixes for bugs found later,
- a project that is not security audited must not be a trust anchor,
- an unlicensed or re-licensed upstream would change what we may build on.

See [ASSUMPTIONS.md](ASSUMPTIONS.md) for what a Rattle proof would and would
not cover, and [STATUS.md](STATUS.md) for how far this track has actually
gotten.
