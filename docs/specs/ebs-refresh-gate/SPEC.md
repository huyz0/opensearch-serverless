# Refresh lag while publishes wait on copies

Status: decided on 2026-12-09 after two design reviews (both "accept with changes", no conflicting changes, so no tie-break; see Design reviews). Item 5 of the EBS plan ("refresh waiting on copies"). The per-index opt-in that made the gate observe by default and enforce per index is [ebs-opt-in](../ebs-opt-in/SPEC.md); the gate itself is [ebs-copy-confirm](../ebs-copy-confirm/SPEC.md).

## Problem

Under `enforce` a writer's commit swap waits until holders confirm the commit's copies (`ShardPublisher::swap_commit` asks `CopyGate::confirm` within the swap deadline; a short commit stays staged; during backoff `gate_ready()` is false and a publish fails `CopiesShort` at once). Whether a client waits for that depends on the refresh visibility mode (`serverless.search.refresh_visibility`):

- `everywhere` (the default) and `serving`: a refresh waits up to 500 ms for the acked tail to reach the readers (`await_visible`) and, when it does and the shard is tail-searchable, publishes nothing. Searches see the writes from the tail; commits come from the lazy publish pass (publish age from `index.refresh_interval`, plus the unpublished-operations bound) and the staged-commit checkpoint.
- `owner`, or any mode when `await_visible` is false (the tail dropped records, or a field kind the tail cannot search): the refresh publishes synchronously and waits on the gate.

The writer keeps acked records for readers in `TailKeep` until `published`, capped at 20,000 records or 16 MiB a shard and 256 MiB a node; past the cap it drops the oldest (`dropped_through`), and the reader's `TailHeld` stops taking records at 100,000 a shard. Writes are never refused or slowed by the tail. So a publish held long enough (a holder slow or gone under `enforce`) ends in: records dropped from the keep, `unheld` set, refreshes falling back to a gated publish that fails `CopiesShort`, and readers refused the gap. Memory stays bounded; the node log keeps the writes durable.

What was measured (ebs-opt-in AC-9, fs store, no latency, `owner`, one write a round): refresh 55/65 ms p50/p99 off against 66/77 ms under enforce. Not measured: S3-like latency, write rates, what a reader sees under the default while the gate holds, how close the keep gets to its cap, and a slow or stopped holder.

## Decisions

### F1. Tail stats first

The writer's `serverless_tail` stats (or the existing tail section) gain, per node: kept records and bytes now and their high-water marks, shards with dropped records (`unheld`), records dropped, refreshes answered from the tail and refreshes that published (fallbacks). Without these the measurement cannot report the keep.

### F2. What a held publish does, pinned by tests

Booted tests with `enforce` and one of two holders stopped (short confirm timeout):

- below the cap (writes × hold < 20,000 records, stated in the test): writes keep acking and every acked write is counted on a non-owner node within 2 s of its ack while no commit publishes;
- once copies are back, the next publish applies (the kept short commit swapped by the checkpoint without a new upload where it was staged) and the keep drops to the records after it;
- past the cap: kept bytes stay within the cap, the shard shows dropped records, a refresh reports `CopiesShort`, and after copies return and a publish applies nothing acked is lost (the count on a non-owner node equals the acked writes).

Whether writes should instead be refused or slowed when the keep would drop under a held publish is a separate decision (its own spec), not built here.

### F3. Measurement; change no default

One ignored, release-run booted measurement, `crates/node/tests/ebs_refresh_gate_measure.rs`: three nodes in two zones over the in-process S3 emulator behind its HTTP front end with the shell's latency profile (the suite rig, extended with zones, local copy directories and holders), 2 copies, a one-shard index with `index.refresh_interval` 1s, modes set through persisted cluster settings. Cells: gate off, observe and enforce × visibility `everywhere` and `owner` × 10, 100 and 1,000 documents a second (paced bulks of 10 documents at the higher rates), 30 s each after a warm-up, plus a stressed cell: enforce, `everywhere`, 1,000 documents a second, one holder slowed by its copy pace. Each cell reports:

- refresh call p50/p99 (one refresh a second) and how many published (under `everywhere` only fallbacks publish);
- ack-to-visible p50/p99 on a non-owner node;
- keep age: the oldest unpublished acked record's age, sampled, p99 and max;
- keep high-water records and bytes, dropped records;
- gate time a commit (`GateStats.micros` over commits), short and busy counts;
- fleet-wide S3 GETs and PUTs a published commit;
- CPU seconds a node.

Results go to RESULTS.md, provisional, with the settings of each cell. The defaults it can inform, each by its own reviews later: `serverless.copies.publish_gate` (stays `observe`?), whether `owner` is workable under `enforce`, and the keep caps or publish age under `enforce`. No default changes in this spec.

## Acceptance criteria

- AC-1: the tail stats of F1 appear in `GET /_nodes/stats` and move as records are kept, published and dropped (unit and booted tests).
- AC-2: with a holder stopped under enforce and `everywhere`, below the cap, a non-owner node counts every acked write within 2 s of its ack while no commit publishes.
- AC-3: once copies are back, the next publish applies and the keep drops to the records after it; a staged short commit is swapped without a new upload.
- AC-4: past the cap with publishes held, kept bytes stay within the cap, dropped records show, refresh reports `CopiesShort`, and once a publish applies every acked write is served.
- AC-5: the measurement runs every cell and prints the figures F3 lists; RESULTS.md records them with the command and date, provisional.
- AC-6: existing booted gate and freshness tests pass unchanged.

## Sub-slices

- G-a: F1 stats and F2 tests.
- G-b: F3 rig extension, measurement and RESULTS.

## As built

- **G-a:** commit 7523cff.
  - The `serverless_tail` node stats section names the fallback counter `fell_back`. It counts a refresh that falls back to a publish, whatever the publish then does.
  - The booted tests run with commit staging checkpointed every 2 s, because the default is 60 s.
- **G-b:** the measurement deviates from F3 in four ways:
  - **Cell length:** 90 s, not 30 s, so that one staging checkpoint (60 s by default) lands inside each cell.
  - **Fleet:** a fresh three-node fleet a cell, with the modes written to the register before start, rather than one fleet with modes set while it runs. Otherwise the keep's high marks, CPU and earlier indices would carry over between cells.
  - **Warm-up:** under enforce, a cell waits until one commit passes the gate.
  - **Rate:** the 1,000-a-second cells reached about 525 acked a second.

  See [RESULTS.md](RESULTS.md). The finding that matters: the keep reaches its 20,000-record bound before the 60 s staging checkpoint, gate on or off, at about 333 records of 200 bytes a second (derived). Past the bound, the publish that makes readers whole again goes through the copy gate. Not recorded above: the kept maxima are sampled every 500 ms rather than read from the high marks; "commits" counts register writes; the 256 KB/s pace applies to every holder; and the run sets `REFRESH_GATE_MEASURE_SECS=90` (the code's default is 30).

## Design reviews

Two independent reviews of the draft (2026-12-09), each briefed with the draft and the code: both "accept with changes", no conflicts. Folded in: the draft assumed back-pressure at the tail's bound, but the keep drops the oldest records and never refuses or slows writes, after which refreshes fall back to a gated publish (`CopiesShort` under enforce with a holder gone), so AC-4 pins what happens and write refusal is left to its own decision; `serving` also answers from the tail (only `owner` publishes synchronously); no tail stats exist, so they come first; "publish lag from a refresh" is undefined under `everywhere`, so keep age is reported instead; the suite rig needs zones, copy directories and holders; a stressed cell with a slow holder is what can inform an enforce default; fallback counts, gate short/busy counts, GETs and PUTs per commit and CPU added; modes set by persisted settings. One review would have dropped `observe` and the `everywhere` refresh-time cells (gate-independent by construction); they are kept because the cells are cheap and show that the client does not wait, while the report says so.
