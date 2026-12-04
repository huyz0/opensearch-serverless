# Janitor: one pin read serves several passes

## Serves

The S3 cost rule (requests scale with nodes and bytes, never with a global population read by every node) and the collector's safety argument in [janitor-point-in-time-pins](../janitor-point-in-time-pins/SPEC.md). Finding: every node that takes writes reads every point-in-time view and every snapshot each pass, so the cost is nodes x (views + snapshots) a minute.

## Change

`JanitorPass` keeps the pin snapshot it took (the live views and the snapshot-held index incarnations, both) for up to `serverless.janitor.pin_reuse_millis` and answers later passes from it. Reuse applies to `JanitorPass` only. The orphan sweep, index delete and the pack pass delete whole containers or packs and keep taking fresh pins.

The rule that stands in for "a snapshot answers each shard once" uses **no clock**:

- Each fresh pin snapshot gets a sequence number from a counter held beside `Memory` in `JanitorPass`. Both halves (`PointInTimePins` and `IndexPins`) are read for one snapshot, and the number is taken before the first request of either.
- A blob sighting records `seen_under`, the sequence number of the snapshot the sweep ran under. A first sighting stores it and deletes nothing.
- A blob may be deleted only by a sweep running under a snapshot with a **greater** sequence number than `seen_under`, and only after the minimum unreferenced time. Passes are serialised by the state lock, so a later snapshot is always read after the earlier sighting. A backward wall-clock step cannot reorder them.
- Reuse is bounded by age on the monotonic clock (`clock::monotonic_millis`): a snapshot older than the setting is dropped. A refresh that fails or exceeds `janitor_max_views` drops the old snapshot; it is never the fallback and the window is never extended.
- `pin_reuse_millis` is read each pass. A smaller value, 0 included, drops an older snapshot at once.
- When the setting is 0 the existing behaviour stays literally: a fresh snapshot each pass, the answered-once guard kept. The sequence rule is the only guard on the reuse path.
- A shard whose sweep was kept from deleting by a pin (a view, a snapshot, or `Everything`) while running under a snapshot that was reused is **not** recorded as swept, so it is due again under the next fresh snapshot. Otherwise a released view's blobs would stay on an idle shard until its next commit.
- Blobs held back by the sequence rule count against `max_watched` as watched blobs do; deletion throughput under heavy churn is therefore at most `max_watched` blobs a shard a window. Documented, not exempted: the memory bound stays.

What does not change: manifest read before pins, two sightings, the minimum unreferenced time, the fail-closed cap, the dry run, no LIST added. The worst effect of reuse is a deletion waiting up to the window longer.

## Acceptance criteria

- AC-1: a blob first seen under snapshot k is not deleted by a sweep under snapshot k, and is deleted under snapshot k+1 once the minimum unreferenced time has passed.
- AC-2: a view made after a snapshot, freezing a commit that still names a blob a later sweep first sees unreferenced, keeps that blob; a later snapshot pins it.
- AC-3: with reuse on, N passes inside the window make the snapshot's requests once (asserted by the meter), and a pass after the window reads again.
- AC-4: with `pin_reuse_millis` 0 the request counts and behaviour of the existing evidence tests are unchanged.
- AC-5: a failed refresh, a pass over the view cap, an `Everything` answer for an unfinished capture and one for an unreadable view are never cached; the old snapshot is dropped and the next pass reads fresh.
- AC-6: a wall-clock step backward between a snapshot and a later sighting does not let that sighting be deleted under the earlier snapshot (the test drives the pass clock backward).
- AC-7: a shard kept by a pin under a reused snapshot is due again after the next fresh snapshot and its blobs are then deleted.
- AC-8: lowering the setting to 0 drops a held snapshot on the next pass.
- AC-9: both halves of a snapshot come from one sequence number: a view-only refresh with a reused snapshot half is not possible.
- AC-10: the setting is registered, dynamic, node scope like its siblings, default 0, bounded 0 to 3,600,000; and a planted violation of the sequence rule is caught in `scripts/selftest-checks.py` with a row in `docs/mechanical-gates.md`.

## Test plan

AC-1, AC-6, AC-7 and AC-8 are written first against the new API and fail to compile or assert before the code exists. AC-2 is the regression the answered-once guard exists for and stays green throughout. AC-3, AC-4 and AC-5 use `janitor_snapshot_pins.rs`'s meter and a recording store.

## S3 request budget

Reuse off: unchanged. Reuse on, window W: the snapshot's LISTs and GETs happen at most once a W per node instead of once a pass (60 s). At 100 nodes, 3,000 views, 200 snapshots, about 3,200 requests per node-pass today (about 320,000 a minute fleet-wide); W of 300 s cuts that to about 64,000 a minute (provisional arithmetic). Sequential depth unchanged. No new request kind. Each node's first read after a restart is spread by a random phase of up to one window so a restarted fleet does not LIST on one tick.

## Switch

`serverless.janitor.pin_reuse_millis`, `Scope::Node`, dynamic, default **0**. The downside is garbage kept up to W longer, never data lost. It flips only after AC-3's request counts and a crash, point-in-time and snapshot test at W = 300,000 pass; keep W at or below the minimum unreferenced time so the added delay stays within what exists. A cache-age gauge is a follow-up.

## Risks

A view or snapshot made after a snapshot that names a blob first seen before it. It cannot: the sweep read its manifest M1 before the sighting, a view made later freezes a manifest published no earlier than M1 (the manifest register is a compare-and-swap that fences a lower term), a publish names only files already known to the commit, so a blob M1 dropped is never named again, and a snapshot of an incarnation writes its protective marker before it reads manifests. Merges, failover (only terms below the live term are judged; inherited blobs are named), restores (new incarnation, first term) and expiry claims (a claim only removes a pin from a view the snapshot already listed) were checked against that argument in review.

## Review record

Two independent reviews, briefed with the code and the options and not with a conclusion, both returned accept with changes and default off. Their changes are applied: the clock comparison became a sequence number (a backward wall-clock step defeated it); the stale-pin due rule (AC-7); one stamp for both halves; drop on failure and on a lowered setting; reuse for `JanitorPass` only; the throughput note; node scope; the planted violation. The review's request arithmetic (about 3,200 requests per node-pass) matches this spec's.
