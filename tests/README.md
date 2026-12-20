# Test strategy

1. Unit tests for path model and deterministic scheduler.
2. Property tests for invariants and boundary values.
3. Deterministic impairment simulation.
4. Namespace/VM integration tests with measured tc behavior.
5. Real Chromium WebRTC interoperability tests.
6. Long-running soak and resource-exhaustion tests.

A scheduler simulator is not a substitute for packet-level integration tests.
