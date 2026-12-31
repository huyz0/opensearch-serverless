# oss-stock-mapping: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 defines the bytes. A change is tested against what Java's own `MapperService` made of a mapping (`tests/fixtures/recorded.txt`, recorded by `MappingRecordings.java`), never an edited expectation. A new case is a new recording.
- What the port cannot reproduce exactly is refused as `Kind::Unsupported`, naming the thing; never guess Java's answer.
- Where Java's output or first error depends on a `HashMap` order, follow it with `java_hash`.
- Sans-IO and depends only on core crates and lower stock crates.
