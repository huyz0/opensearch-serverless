# oss-stock-allocation: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 defines the rules. A change to the routing core is tested against what Java's own `AllocationService` made of a recorded state (`tests/fixtures/allocation.txt`, recorded by `AllocationRecordings.java` with Java assertions on), never an edited expectation. A new case is a new recording.
- Sans-IO: no clock, no randomness, no thread. The host gives each round its `Clock`, its `AllocationIds` and the `DelayClock` the last round returned.
- Where Java's outcome depends on a `HashMap` or `HashSet` iteration order (the in-sync trim, the dead-node order), follow it through `java_hash`; where it depends on a list order (promotion ties), keep the list in Java's order.
- An assigned copy is named by its slot; slots are never reused within a round, so a list of slots taken before a step still names the same copies after it, as Java's copied lists of objects do.
- Depends only on core crates and lower stock crates.
