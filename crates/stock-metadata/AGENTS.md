# oss-stock-metadata: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 defines the result. A change is tested against what Java's own service made of a state (`tests/fixtures/delete.txt`, recorded by `DeleteRecordings.java`), never an edited expectation. A new case is a new recording.
- Executors are pure: a state in, a state or Java's exception out. No clock, no I/O, no settings lookups; the leader passes time and limits in.
- Where Java's output or message depends on a `HashSet` or `HashMap` order, follow it with `java_hash`.
