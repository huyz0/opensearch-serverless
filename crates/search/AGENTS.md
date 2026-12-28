# oss-search: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Core: knows nothing of where a shard's files live. No bucket, register, write log or cluster code; a request counted against the object store is the reader's to test, not this crate's.
- A shard is a `SearchShard<K>` of some `ShardKind`; index metadata is read through `IndexInfo`, settings through `oss_types::settings::Source`. Never add a method that names one kind.
- Unit tests open their shards from memory (`test_shard`).
- A search body is never parsed whole: it streams through `dsl::Recorder`, whose growth is reserved before each chunk. Every ported rule cites its Java at 3.10.0 in `port-map.tsv`.
