# oss-stock-tls: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Behave as the security plugin 3.10.0.0 behaves on the transport, and cite the Java class a rule comes from. A plugin setting this crate does not implement is refused by name at start, never ignored.
- The session lock is never held during socket I/O; records leave in the order they were sealed, under the write lock. A change to `session.rs` keeps the duplex test at 16 MiB with a key update green.
- Serverless never builds this crate: only oss-node's `stock` feature depends on it.
