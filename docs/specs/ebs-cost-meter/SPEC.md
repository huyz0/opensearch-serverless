# EBS cost meter: state operations, cross-zone bytes and disk operations

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), Consequences: in EBS mode "S3 requests are the bill" becomes "state operations, cross-AZ bytes and provisioned IOPS are the bill", and "the meter needs cost classes for each mode before EBS slices can carry request-budget rows". EBS plan item 8, last line: cost-meter kinds for state operations, cross-AZ GB and IOPS, with a worked example against S3 mode.

## What exists

- `oss_blob::Meter` counts every object-store attempt by `S3Op` and `PriceClass`, with body bytes; `RequestCost`, the usage ledger and every `.requests` budget row read it. `FsStore` counts through one too, but its meter records a put as one `Put` and does not see the `sync_all` of the staged file or the parent directory syncs inside it (crates/blob/src/fs/mod.rs).
- `StateStore` (crates/blob/src/state/mod.rs) is the seam for registers: read, swap, create, delete, list. Its object-store adapter's calls are also S3 requests; the state role's Raft backend (another thread) is counted nowhere.
- `oss_cluster::zones::ZoneTraffic` counts payload bytes by path and action under one mutex, and nothing records into it in production: the coordinator's `ZoneMeter` is used only by its tests. Peer calls go out from oss-node through `oss_transport::client::Client::call`, which knows a `PeerId` (address and ephemeral id) and the encoded frames. oss-transport depends only on oss-mem; oss-cluster depends on oss-transport.
- The quorum log writes through its `Disk` and `DiskFile` seams (crates/quorum-log/src/disk.rs: open, append, read_at, sync, truncate; names, remove, sync_dir, lock); the writer's measurement test carries a counting disk (crates/writer/tests/it/quorum_log/measure/fsync.rs). Local copies write extent files through an `FsStore` and pin logs outside it (`pin_syncs`).
- Measured, provisional (docs/specs/ebs-quorum-measure/RESULTS.md, Measurement 4 and Measurement 5): 2.0 to 6.5 cross-zone wire bytes a record byte with two peers, wire bytes including the request and answer headers; about 3 fsyncs a node an ack at light load; EBS IOPS under 1,400 a node by a stated rule that RESULTS calls optimistic (about 2,800 for small records if the fdatasync after a growing write is another I/O), and journal throughput up to 250 to 280 MB/s a node for large records, past gp3's 125 MB/s baseline.

## Decision

Decided 2026-12-10 by two independent design reviews, which agreed on K1, K3 to K5 and on the transport recorder, and a tie-break on how a peer's zone is known (Y, two to one).

- **K1, counters at each seam, assembled in the node.** Not one `CostMeter` type: no crate below transport, quorum-log and blob can hold it, and `S3Op`/`PriceClass` stay S3's billing classes (extending them would leak into `RequestCost`, the ledger and every request row). Each seam owns lock-free counters in its own crate: a `MeteredState` wrapper in oss-blob, a counting `Disk` in oss-quorum-log, an exchange tap in oss-transport, local-copy disk counters in oss-node; oss-node draws them together.
- **K2, where each kind is recorded.**
  - State operations: `MeteredState` over any `StateStore`, counting each call by kind, a failed one too (an ambiguous write is billed), labelled with its backend. On the object-store backend the same operation is also an S3 request: two views of one cost, never added together.
  - Cross-zone bytes: recorded once, in `Client::call`, through a tap trait set once on the client (`exchanged(zone, action, sent, received)`), as wire frame bytes: the encoded request frame when it is written (a call that fails before writing counts nothing) and the answer frame when one is read. `PeerId` gains `zone: Option<Arc<str>>`, filled by each caller from the same lease that gives the ephemeral id (`NodeLease::zone`); `None` counts as unknown. The tap's counters are atomics indexed by a table of actions registered at boot, the rest under `_other`; no lock on the call path. `ZoneMeter` is retired; `ZoneTraffic` keeps its stats shape as the node's view.
  - Disk operations: the measurement test's counting disk moves into oss-quorum-log (appends, bytes, reads, syncs, directory syncs) and the measurement uses it; local copies count their extent-file writes and syncs, reads served from disk and pin-log appends and syncs in local_copy.rs, not from the `FsStore` meter. The state role's own disk is left to that thread.
  - IOPS are an estimate from the raw counts under two named rules: optimistic (one operation an I/O of up to 256 KiB, rounded up I/O by I/O; fsync none) and pessimistic (the same, plus one for each fsync), shown with bytes a second.
- **K3, budget rows.** The same table, docs/request-budgets.md, read by `oss_testkit::budget::check`, retitled from object-store requests to cost budgets with a rule per unit. The objective's last segment names its unit, from a closed list of the suffixes the table uses today plus `state_ops`, `cross_zone_bytes`, `disk_ops` and `disk_bytes`; check-budgets.py refuses an unknown suffix, with a planted violation in scripts/selftest-checks.py and a row in docs/mechanical-gates.md. A byte or disk row is `exact` only where its test fixes ids, headers and grouping (one append acknowledged before the next); otherwise `max` with its tolerance stated.
- **K4, what is shown.** Node stats always carry a `serverless_cost` section (not a stock metric, zeros where nothing ran): state operations by kind and backend, transport bytes by path and action, disk counts by stream with both IOPS estimates labelled as such.
- **K5, the worked example.** docs/ebs-cost.md: the monthly bill of one example node in the S3-backed mode and in EBS mode, from list prices stated with their date and the measured ratios (cited by RESULTS heading), including EBS capacity for replica journals and copies, throughput past the baseline, and the bytes an AZ loss re-copies; labelled provisional. It reads rates from two samples of node stats over an interval and says so.

## As built

- **CM-i: state operations and units.** `oss_blob::state::MeteredState` wraps any `Arc<dyn StateStore>` and counts each call by `StateOp` (read, swap, create, delete, list) into a shared `StateCounts` labelled with its backend, before the inner call, so failures count; `StateCounts::json` draws them. check-budgets.py refuses an objective whose last segment is not on its `UNITS` list (every suffix in the table today plus `state_ops`, `cross_zone_bytes`, `disk_ops`, `disk_bytes`); the selftest's budget cases now use `a.requests` so each still fails for its own reason. The table is retitled cost budgets with a rule naming the units. The quorum log test rig counts its state operations; rows: a writer's first epoch 2 state operations, appends in an open epoch 0. Nothing installs `MeteredState` in a node yet: CM-v draws node stats.

## Acceptance criteria

- AC-1: a random sequence of `StateStore` calls through `MeteredState` counts each kind exactly as issued, failures included, and returns the inner store's results unchanged (red with a planted miscount).
- AC-2: a transport call with a peer zone different from the node's counts its request and answer frame bytes as cross zone under its action; the same zone and an unknown zone count apart; a call failing before it writes counts nothing, one failing after counts its request frame only; the call's result is unchanged. The tap takes no lock (by reading, and an action past the table counts under `_other`).
- AC-3: the counting disk in oss-quorum-log counts a fixed sequence of appends, reads and syncs exactly, and both IOPS estimates equal a hand count; the writer's fsync measurement uses it.
- AC-4: a holder's copy of a shard counts its extent-file bytes and writes and their syncs, a read served from disk counts its bytes, and a pin-log append counts its sync.
- AC-5: check-budgets.py refuses a row whose unit suffix is not on the list (planted violation seen red) and accepts every row in the table today.
- AC-6: budget rows of each new unit on an existing path: a register swap's state operations (in-memory backend), a quorum-logged write's cross-zone bytes, a copy confirmation's cross-zone bytes, a replica's disk operations for one acknowledged append; each states `exact` or `max` as K3 says.
- AC-7: node stats always show `serverless_cost` with the three families, and a booted holder's counts move after a write.
- AC-8: docs/ebs-cost.md carries the worked example with every input named and sourced, says which figures are measured (by RESULTS heading) and which assumed, and never adds a state operation to the S3 request it also is.
- AC-9: no new object-store request: every existing request row passes unchanged.
- AC-10: the tap's cost on a peer call is measured against the existing transport bench; if it is not negligible, it goes behind a persisted setting.

## Slices

- CM-i: `MeteredState` (AC-1), the unit list in check-budgets (AC-5), a state-operations row (AC-6, part).
- CM-ii: the transport tap, `PeerId.zone`, `ZoneMeter` retired (AC-2, AC-10), cross-zone rows (AC-6, part).
- CM-iii: the counting disk moved into oss-quorum-log (AC-3), a disk row (AC-6, part).
- CM-iv: local-copy disk counters (AC-4).
- CM-v: node stats (AC-7) and the worked example (AC-8).
