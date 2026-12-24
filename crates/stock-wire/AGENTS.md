# oss-stock-wire: agent notes

Read [README.md](README.md) first (what this crate owns, depends on, and its entry points), and the root [AGENTS.md](../../AGENTS.md) for the invariants.

Local rules:

- Stock OpenSearch 3.10.0 defines this wire (`WireVersion::SHELL`). Every codec is tested against bytes the Java's own classes wrote, kept under `tests/fixtures/`; a change that alters bytes needs a new recording, never an edited expectation.
- A variant this crate does not port (a request field, a named writeable, a version gate) is refused with an `Error::Unsupported` that names it. It is never skipped or guessed: stock writes most variants with no length prefix, so a skip mis-decodes everything after it.
- Sans-IO: no sockets, no threads, no blob store. Callers hand in bytes and get values back.
- One module directory a family, each owned by one slice: `bulk/` and `get/` (D1), `search/` (D2), `aggs/` (D3). Shared pieces (`shard`, `common`, `error`, `actions`) change only by the smallest hunk, after a rebase.
- Counts and lengths read off the wire are checked against the bytes left before anything is allocated (`Input::count`).
