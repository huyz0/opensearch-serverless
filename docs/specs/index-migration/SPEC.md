# Index migration, slice 1: copy a hybrid index, or a subset of it, into another online

## Serves

[ADR 0220](../../adr/0220-an-index-moves-into-another-online-whole-or-by-query.md) items 1 to 10, `mode: copy` only, sources on the S3 write log. `move` cleanup (item 9), a segment-level copy, stock sources and cross-cluster replication are later slices.

## Change

New: `crates/node/src/writer/migrate/` (record, run, per-shard worker, subset matcher, source guard, the count before the cutover), `crates/node/src/migration_route/` (route, start checks, runner thread), `crates/node/src/alias_route/cutover.rs` (cutover), the record in the catalog registers through `oss-meta`, settings under `serverless.migration.*`, the subset count `crates/search/src/subset_count.rs`, and the Rust-only transport action `internal:serverless/migrate/count` (`crates/transport/src/actions/migrate.rs`) a target shard's holder answers, the target seal `crates/node/src/writer/migrate/seal.rs`, the resume (`crates/node/src/migration_route/launch.rs`) and its sweep of the target (`crates/node/src/writer/migrate/sweep.rs`, the writer's id page `crates/writer/src/index/ids.rs`, and the Rust-only transport action `internal:serverless/migrate/ids`), and the forwarded bulk's Rust-only trailing extension (`crates/transport/src/actions/write_extension.rs`: client versions and the run's generation, written only when set, sent under the Rust-only action `internal:serverless/document/bulk_extended`). Reused, not changed in behaviour: the node-log pin and tail reader the split mover uses (`crates/writer/src/split/tail.rs`, `log/committer/pin.rs`), made callable with the pin's time and byte bound as arguments, and its lapse naming which bound it passed; the writer's hold (quiet guard) and item re-planning; `_aliases`.

Not changed: the split mover, `_reindex`, the stock member, `crates/node/src/stock/rest/`, `scripts/stock-switch/`.

## Acceptance criteria

- AC-1: `POST /_serverless/migrations/{id}` with an existing `hybrid` source and target creates the record and answers `{"accepted":true}`; a missing index, a quorum-log or `ebs` source, a source equal to the target, `mode: move`, and a `query` outside term/terms/range/exists/bool over keyword, numeric, date or boolean fields (or using `now`) are each 400 naming the reason, and write nothing.
- AC-2: a whole-index copy of a 3-shard source under continuous writes, updates and deletes ends with the target holding exactly the source's live documents (ids and `_source`) at the fence, checked by a ledger of acknowledged writes.
- AC-3: a subset copy (`term: {tenant: a}`) under writes in which documents enter and leave the subset ends with the target holding exactly the source's live documents matching the query at the fence, and none that left it.
- AC-4: writes held during the fence are acknowledged once released, none is refused, each lands where the subset rule sends it, and the hold is at most `hold_millis` plus one tail round; a hold that passes `hold_millis` (forced by a stalled tail) abandons the cutover with every held write applied to the source and the record back in `catching_up`.
- AC-5: after cutover the alias names the target only (a filtered alias loses its filter), and a write through the source that matches the query within the guard window is refused retryable (or forwarded), never silently applied to the source alone.
- AC-6: a target bulk carrying a migration generation the target's seal has sealed is refused, so a delete sent by a runner paused across cutover does not remove a document written after it. A start seals every earlier run into the target; a cutover seals its own run before an alias moves; a forwarded copy keeps its version. (The seal is its own register, not the descriptor the Java shell shares: ADR 0220 item 6, as built.)
- AC-7: a takeover of a source shard mid-copy stops the run at its next tail round, naming the shard; `POST /_serverless/migrations/{id}/_resume` on the node that now writes every source shard re-copies each shard from its commit, deletes target documents absent from the source subset, and the run still meets AC-2. A resume of a run whose target seal already sealed it, or that a later run replaced, is refused; a run left `copying` or `catching_up` resumes only once no live lease names its node's process. Each tail round advances the pin past what it read, so `pin_millis` and `max_pinned_blobs` bound the gap between two rounds (the copy being the first): a run waiting for its signal longer than `pin_millis`, or while the node writes more than `max_pinned_blobs` blobs, still meets AC-2, and a gap past either fails the migration naming the setting.
- AC-8: `_cancel` before cutover leaves the source untouched and readable, the target kept, the record `cancelled`; `wait_for_signal` holds the run before the fence until `_signal/{name}` arrives. Both are taken on any node, written into the record and told to the run's node.
- AC-9: the validation compares the subset count with the target's inside the fence, before the alias moves, and fails the migration when they differ (forced by a document written to the target behind the runner); a start into a target that holds documents, or whose mapping of a field the query names differs from the source's, is refused 400.
- AC-10: the request counts are within the budget below, counted by the emulator's meter, and the run lists nothing.
- AC-11: each `serverless.migration.*` setting is a dynamic persisted cluster setting with the stated default and bounds, refused out of bounds, and read with no environment variable.
- AC-12: every run has an entry in one of a fixed count of registry buckets, written before its record and marked final after it; `GET /_serverless/migrations` (administrators only) pages through the buckets by cursor, reading at most 16 bucket pages a call and never a record or a LIST, and counts the entries it returns by state.
- AC-13: a run whose node's process is gone is taken over with no write and no resume asked: the owner of its registry bucket, on its first view of the live members and on each departure, ends it as its record says (final: marked final; a cancel asked: `cancelled`; no seal generation yet: `failed`) or has the node writing source shard 0 open the source and resume it, which cuts over; a resume refused for good is written `failed` with why; an entry with no record past 10 minutes is removed; the run of the stopped process, once it reaches the store again, writes nothing more. The pass reads the bucket count once, then one GET an owned bucket page, and writes and lists nothing until it judges a run.
- AC-14: a run that failed for a reason that may pass (a lapsed pin or lease, a shard let go, a fence held too long, a count not made, the store, a target refusal of 429 or 5xx) is resumed on its own, with no resume asked, after `serverless.migration.retry_millis` doubling each attempt to 10 minutes, at most `serverless.migration.max_attempts` times (default 3; 0 resumes none), its record counting `attempts` and naming `retry_at_millis` while it waits; a check that found source and target apart, a later run into the target, a target refusal below 429 or between 430 and 499, a source the run cannot read, a deleted source and a panic are never resumed on their own. A run waiting is `active` in the registry; a cancel ends it `cancelled` at once, and a cancel asked before the failure ends it `cancelled` too; a retry never resumes a record that stopped waiting; a resume asked starts the count again and a takeover keeps it; if its node is gone, the owner of its bucket has the source's writer resume it, on another node too.

## Test plan

- AC-1, AC-11: HTTP tests through the real routes in `crates/node/tests/migration/route.rs`, red first because the route is absent.
- AC-2 to AC-9: `crates/node/tests/server/migrate_*.rs`, `migration_route.rs` and the 3-node `cluster_suite.rs`, real nodes over the emulated S3 front end with the ledger writer the split mover's tests use; AC-7's stop, lapse and sweep in `crates/node/tests/server/migrate_lapse.rs`, its resume through the route in `migration_route/resume.rs` and across nodes in `cluster_suite.rs`, the seal's refusals in `seal_tests.rs`. Each red first against a runner without that step (no tail, release-not-forward, no guard, no seal, no restart).
- AC-10: the meter, rows `migration.copy.*` in docs/request-budgets.md, in `crates/node/tests/server/migrate_cost.rs`; the seal's rows `migration.seal.*` in `crates/node/tests/roles/bulk_handler.rs`.

## S3 request budget

| Operation | Requests |
|---|---|
| start | catalog reads of source and target descriptors, 1 conditional create of the record |
| per shard copy | about `s`+3 GETs to restore C, target writes as any bulk |
| tail | the split mover's tail row: 1 header GET per log blob holding the shard's records, 1 slice GET when it holds records past the checkpoint |
| record | 1 conditional PUT as the run begins (its node and seal generation), per phase change and per `checkpoint_bytes` copied |
| start seal | 1 GET and 1 conditional create or swap of the target's seal (`migration.seal.start.requests`) |
| cutover | alias change as `_aliases`, 1 GET and 1 conditional swap of the target's seal (`migration.seal.cutover.requests`) |
| resume sweep | per target shard, one refresh and read of a page of 1,000 ids at its holder (no store request beyond what a refresh reads), one realtime get per id on the source shard, the deletes as any bulk; no LIST |
| per migration group at a target holder | 1 GET of the seal while the run is open, 0 once seen sealed (`migration.seal.bulk.requests`, `.sealed_bulk.requests`) |
| measured, a quiet 200-document 1-shard copy | `migration.copy.gets`, `.puts`, `.lists` (0, exact) |

## Switch

None: the route does nothing until called ([ADR 0220](../../adr/0220-an-index-moves-into-another-online-whole-or-by-query.md) item 12).

## Risks

- The pin keeps the node's log since the run's last tail round: a long copy (the first gap) on a busy node stores more; `max_pinned_blobs` bounds each gap and AC-7 checks the bound. A run waiting for its signal keeps its source shards held (the `Migrating` token) for as long as it waits.
- The one-document matcher could disagree with Lucene on an edge (dates, keyword normalizers): AC-3 runs both on the same documents; normalizers are refused in slice 1 if they disagree.
- A client writing through a stale alias after the guard window lands in the source: stated in docs/compatibility.md as a limit, with the window a setting.
