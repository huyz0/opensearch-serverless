# oss-testkit

Test-only support shared by every crate's tests: a counting global allocator that records the peak, and helpers to assert peak memory under load. A dev-dependency only; never a normal dependency.

## Owns
Test-only helpers: a counting allocator for peak-memory assertions, temporary directories, ports a test names before anything binds them, the request-budget table's checker, and the reader of stock transport recordings.

## Depends on
Nothing in the workspace; lucene-rust behind the `index` feature.

## Entry points
`src/lib.rs` re-exports them: `counting_allocator()` for a `#[global_allocator]` static (the pinned `cap` crate, so no `unsafe` here), `PeakWindow` for peak, live and allocated bytes since a start point, and `assert_peak_below`. Put each peak test in its own integration-test binary: the counters are process-wide. `TempDir::new(label)` is a fresh directory removed on drop. `ports::spare_port()` is a port below the kernel's ephemeral range, reserved for the test process's lifetime by a lock file under the temp directory, so no other test process can be handed it and no `bind(0)` can take it; use it for any port a node, voter or emulator must be told before it binds (never bind port 0 and close it again). With the `index` feature, `index::blobs(base, &Spec)` builds a one-shard index with lucene-rust and lays it out as the shell's blobs, for tests that need more documents, segments or fields than a recorded fixture. `budget::check(key, measured, detail)` holds a measurement to its row of [docs/request-budgets.md](../../docs/request-budgets.md), which is compiled in; `OSS_REQUEST_BUDGETS_RECORD=1` prints instead of checking ([spec](../../docs/specs/request-budgets/SPEC.md)). `stock_fixtures::FixtureSet::recorded("3.10.0", name)` opens a recording of a real stock cluster's transport frames under `fixtures/stock-3.10.0/`, made by [scripts/stock-rig](../../scripts/stock-rig/README.md) ([spec](../../docs/specs/stock-rig/SPEC.md)).
