# Rattle verification track

Isolated from the Rust production workspace.

1. Pin exact upstream Rattle commit and license.
2. Verify compiler build and CPU feature requirements on Linux x86-64.
3. Port pure deterministic logic first (scheduler/state machine).
4. Share golden input/output fixtures with Rust.
5. Record proof assumptions and trusted computing base.

A proof over Rattle source/IR does not automatically prove Linux syscalls, external
libraries, cryptography, codecs, network behavior, or every compiler backend.
