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
