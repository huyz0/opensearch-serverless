# oss-stock-wire: agent notes

Read [README.md](README.md) first, and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock 3.10.0 (`WireVersion::SHELL`) defines this wire. Codecs are tested against bytes Java's own classes wrote (`tests/fixtures/`); a byte change needs a new recording, never an edited expectation.
- A variant not ported is refused with `Error::Unsupported` naming it, never skipped: stock writes most variants with no length prefix.
- Sans-IO. Depends only on core crates (`oss-transport`) and other stock crates.
- One module directory a family: `bulk/`, `get/`, `search/`, `aggs/`, each with its own action names and its own port-map rows, kept right after its `mod.rs` row. `search/` owns hits, top docs and sort values, which `aggs/` imports. Shared files (`shard`, `common`, `generic`, `format`, `error`, `actions`) change by the smallest hunk, after a rebase.
- Search and aggregation codecs reuse `oss_transport::actions::search_shard` where its bytes are stock's.
- Counts are checked against the bytes left before allocating (`Input::count`).
