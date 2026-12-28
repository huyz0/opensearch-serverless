# oss-shard-engine: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Core family: depends on core crates and lucene-rust only. Bucket formats (`oss-format`) and the stock translog stay in the crates that wrap this one.
- No translog here: what makes an operation durable belongs to the caller (the node write log, or the stock engine's translog). Behaviour only one engine needs goes in that engine, so a change here changes both.
