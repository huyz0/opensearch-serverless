# State store seam

## Serves

[ADR 0900](https://github.com/huyz0/opensearch-serverless/blob/feature/ebs-mode/docs/adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) (on `feature/ebs-mode`), slice 1: the `StateStore` plug, so a later state backend (etcd, the built-in `state` role) can replace object-store registers.

## Change

- `oss_blob::state::StateStore`: a trait for register operations (read, swap, create, conditional delete) and one bounded prefix listing, with the semantics [ADR 0007](../../adr/0007-registers.md) gives registers today.
- `oss_blob::state::BlobState`: adapts any `Arc<dyn BlobStore>` to it, one call to one call.
- `oss_blob::state::MemState`: an in-memory backend that is not a blob store, for tests and later simulation. It is not durable.
- `oss_blob::state::conformance`, behind the `conformance` feature: `check` (one client), `check_size_bound` (the backend's `max_value`) and `check_shared` (two clients of one store) return the first violation found.
- `list` visits each key with its stored length (8-byte generation plus value), as `BlobStore::list_prefix` does.
- The trait states that an `Err` from a write is ambiguous (it may have applied), that generations increase, that a re-created register's generation is fresh with overwhelming probability on the object-store and in-memory backends, and each backend's largest value (`max_value`).

What does not change: no caller moves, no blob format changes, no request pattern changes.

## Acceptance criteria

- AC-1: `check`, `check_size_bound` and `check_shared` pass on `BlobState` over the emulator, over the S3 client on loopback (two clients), over `FsStore` (two stores on one directory), and on `MemState`.
- AC-2: The kit names the expected check for each of 31 planted faults in `tests/state_conformance_faults.rs` (generations, conflicts and their named generation, deletes, re-creates, listing order, cursor, page bounds, sizes and deletes, the race, the size bound), and for two clients that do not see each other's writes. A check with no planted fault is named there with the reason.
- AC-3: The race repeats, up to 5 rounds, until a round has a winner. Of 8 threads racing to swap from one generation, at most one reports `Applied`, and a read afterwards finds the winner's generation and value. A round with no winner is allowed only when racers' answers were ambiguous (an error or `Conflict(None)`), and the register holds the start value or one racer's value at a later generation.
- AC-4: A register deleted and re-created, by `create` or by a swap from absent, refuses a swap carrying a generation from before the delete, on every passing backend.
- AC-5: Through `BlobState` over the emulator, each operation records the same meter counts as the direct `BlobStore` call: read 1 GET-class, swap as `swap_register`, list 1 LIST.
- AC-6: `MemState` listing returns keys in byte order with their stored length, honours `start_after` and `max_keys`, and sets `truncated` only when keys remain.
- AC-7: `MemState` charges `ENTRY_OVERHEAD` per register against its bound, and refuses a write past the bound without changing anything.

## Test plan

- AC-1, AC-3, AC-4, AC-6: `crates/blob/tests/state_conformance.rs` runs the kit over each backend. Before the kit exists the test does not compile; then each check is seen failing against a planted fault (AC-2).
- AC-2: `crates/blob/tests/state_conformance_faults.rs` runs the kit over 31 planted faults and asserts the check each one fails.
- AC-5: `crates/blob/tests/state_conformance.rs` compares meter snapshots, direct against adapted.

## S3 request budget

Unchanged. `BlobState` forwards each call once, and AC-5 asserts it.

## Switch

None: a new seam with no caller has no behaviour to switch. Callers move behind the EBS mode switch in later slices.

## Risks

- The trait could freeze S3-shaped semantics, such as a random first generation and listing cost, that a Raft backend would not want. Mitigation: the kit checks only what callers rely on (ADR 0007's guarantees), not how a backend implements them.
- `MemState` could drift from the blob semantics. The same kit runs on both.
