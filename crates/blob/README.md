# oss-blob

New live sources default to 64 durable journal partitions. The opt-in
wide layout groups 4,096 journals under 32 discovery prefixes. Ingest leases
determine the host serving each partition. The shard and pack keys
stay fixed as hosts change. The separate `--logical` layout uses the same
placement with timestamped records and bounded checkpoint searches.

[`BranchStore`](src/branch/mod.rs) mounts a writable child of a
[live catalog](../../docs/how-to/live-branches.md) or
[sealed prefix](../../docs/how-to/branch.md).

The only path to the object store. Every S3 call goes through here and is counted.

## Owns
The S3 request kinds and their price classes (`src/op.rs`), the per-request meter (`src/meter.rs`), the blocking `BlobStore` trait ported from the shell's blob-container use (`src/store.rs`, with `src/chunk.rs` and `src/error.rs`), the filesystem store (`src/fs/`, `serverless.store.type = fs`, the Java's `FsBlobStore` key layout) and the `serverless.store.*` settings (`src/settings.rs`), the in-process S3 emulator behind the `emulator` feature (`src/emulator/`) with its S3 HTTP front end for testing the client (`src/emulator/http/`), registers, small blobs written by compare-and-swap on a generation in the Java's wire format (`src/register/`, with each backend's part in `src/emulator/register.rs`, `src/s3/register.rs` and `src/fs/register.rs`), and the S3 client (`src/s3/`): `ureq`, SigV4 written here, path-style addressing, and retries that record every attempt ([ADR 0005](../../docs/adr/0005-io-model.md)). It is the only crate allowed an S3 client dependency (`scripts/check-s3-access.py`).

## Depends on
`oss-types`, `oss-mem`; externally `ureq` (rustls), `sha2` and `hmac`, `getrandom` (first register generations) and, on Unix, `rustix` (the POSIX record lock Java's `FileChannel.lock` takes), each pinned at an exact version.

## Entry points
`PooledStore` streams bodies through the node's buffer pool and answers `BlobError::Busy` when it is empty; request paths use it rather than passing their own buffers. `BlobStore` (get, put, create_if_absent, head, delete, delete_many, list_prefix, read_register, swap_register, create_register, delete_register), `S3Store::new(S3Config::new(endpoint, bucket, region, Credentials::new(..)))`, `FsStore::new(root)`, `HedgedGets::new(store, hedge, budget)` with `GetHedge::apply(settings)` to send a ranged read of at most 1 MiB a second time when slow (`serverless.store.get_hedge.*`, off by default; [docs/specs/blob-get-hedge/SPEC.md](../../docs/specs/blob-get-hedge/SPEC.md)), `Rounds::new(store)` (behind `emulator`) for a path's round-trip depth in the request-budget gates, `StoreSettings::parse(source)` over the definitions in `settings::SETTINGS`, `Emulator::new(capacity, seed)`, `emulator::http::S3Server::start` for client tests, `Meter::record` (once per attempt, retries included), `S3Op::price_class`. Contract and criteria: [docs/specs/blob-store/SPEC.md](../../docs/specs/blob-store/SPEC.md), for the filesystem store [docs/specs/fs-store/SPEC.md](../../docs/specs/fs-store/SPEC.md), for the S3 client [docs/specs/s3-client/SPEC.md](../../docs/specs/s3-client/SPEC.md), for registers [docs/specs/registers/SPEC.md](../../docs/specs/registers/SPEC.md), and for batch deletes [docs/specs/blob-batch-delete/SPEC.md](../../docs/specs/blob-batch-delete/SPEC.md). `tests/rustfs.rs` runs the client against a RustFS binary when `RUSTFS_BIN` names one. Adding a new kind of S3 call: [docs/how-to/add-an-s3-call.md](../../docs/how-to/add-an-s3-call.md).

For new versioned S3 sources, `LiveStore::initialize_versioned` selects
one CAS head per journal. The optional `versions::Versions` interface
addresses immutable versions for reads and collection. See the
[deployment constraints](../../docs/how-to/live-branches.md#versioned-s3-journals-experimental).
