# oss-ext-grpc: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Only `oss-node` depends on this crate ([ADR 0080](../../docs/adr/0080-one-plugin-system-three-tiers.md)). It gives a plugin process no capability: a gRPC plugin has `identity` and nothing else.
- Nothing starts before the first call: no thread, no runtime, no connection, no timer. A connection that drops is reopened by the next call and by nothing else.
- The response is read under a bound the caller reserved (`max_out` plus the message overhead); a peer's length is never trusted to size a buffer.
- Every call ends at its deadline, whatever the peer does.
- A misbehaviour is a test in `tests/client.rs` against `tests/support`'s server; add one before changing what the client tolerates.
