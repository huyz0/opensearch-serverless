# Shedding idle held shards past the high disk mark

Status: decided 2026-12-08 after two design reviews, both of which chose O2 with the changes folded in below.

## Problem

docs/specs/ebs-disk-weights left H2 (partial evacuation) for later. That spec put a `high` holder last in the holder ranking, refused copies past flood stage, and let a writer release holders it stopped asking. Together these move every *active* shard off a `high` node: its next publish asks other holders first, and the swap releases the `high` one. An *idle* shard has no next publish, so its pins stay on a `high` node indefinitely. Pins are never evicted. They are bounded only by their count share (70% of `_MAX_EXTENTS`), not by the filesystem's free space. A node can reach `high`, then flood, because of idle pins alone. From then on it refuses every new copy and nothing frees space.

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) section 2: "Weights alone cannot move one large shard off a full node, so a sparse override set may be needed. If it is, it gets its own ADR."

Facts that bound the design:
- Hybrid is the only storage mode served. `index.serverless.storage.mode: ebs` answers 501, so S3 holds every published commit durably. Huy (2026-12-07): in S3-backed mode, warm copies are best effort, for latency and availability, not durability. Repair skips idle shards there.
- A holder confirms only after copying, and then checks that the set is still pinned (`kept`, crates/node/src/local_copy/held.rs). A set dropped during a copy therefore answers `Busy`, never a false `Confirmed`.
- A writer may publish counting a confirmation for up to the gate's hard cap (60 s, docs/specs/ebs-confirm-timeout) plus the swap room (15 s) after that confirmation was answered. The drain's barrier is 75 s for the same reason.
- The disk class is re-read on every settings poll (default 10 s) in crates/node/src/boot/follow.rs, with hysteresis: it gets worse at once and better only after two reads below the next mark down.
- Stock OpenSearch relocates shards off a node past `cluster.routing.allocation.disk.watermark.high`.

## Options

- O1. A sparse override-set ADR. A per-shard placement override is kept in the state store: "holder X replaces holder Y for shard S". A `high` node writes overrides for its largest shards, the gate asks the override first, the new holder copies, then the old one releases. This works in both modes and copies before letting go. Cost: a new metadata register written per moved shard, read by every writer gate on a miss. It also needs an ADR, a format, and GC of stale overrides.
- O2. Shed idle pins, in hybrid. A holder whose class is `high` or `flood` drops all pins of one held shard per settings poll. A shard qualifies only if no confirmation for it has started or finished for longer than an idle window, which is at least 75 s and defaults to 10 min. The largest qualifying shard goes first. Shedding stops when the class falls below `high`. It uses no copy and no request. The shard goes back to S3 for durability, its readers fall back to peers or S3, and its next publish asks holders afresh from the tiered ranking. A copy-first variant for EBS-only belongs with the EBS-only repair walk (plan item 2), which already has to copy before it lets go.
- O3. Nothing more. Accept that idle pins can wedge a node at flood until an operator drains it.

## Decision

O2. Both reviews chose it on its merits. It is local, makes no S3 or state-store request, and matches stock's behaviour of acting past the high mark. In hybrid it only gives up warm copies that Huy ruled best effort. O1's register costs a write per move plus a read on every gate miss, which is only justified once copies are the durable tier (EBS-only). It is deferred to that slice, together with a copy-first walk. O3 leaves a node stuck at flood.

Why shedding may skip the copy the drain makes: the drain evacuates every shard of a node that is leaving, active ones included, and keeps the cluster's copy count where it was. Shedding gives up only shards that no writer has asked about for longer than a counted confirmation can live. Their durable copy is in S3, and their next publish asks holders afresh from the tiered ranking.

### Shape

- Settings (persisted, dynamic, Rust-only: no stock key fits; stock's relocation is governed by the watermarks, which are already reused):
  - `serverless.copies.shed_idle.enabled`, default `true`;
  - `serverless.copies.shed_idle_after_millis`, default `600000`, bounded from `75000` to `86400000`. The minimum is the gate's hard cap plus the swap room (`MAX_CONFIRM_TIMEOUT_MILLIS + 15000`), asserted at compile time to be at least the drain's `BARRIER`.
- Idle clock (reviews: `kept` returning true is not the answer; the holdings record write can take seconds after it):
  - The holder (crates/node/src/copy_confirm.rs) calls `CopyFiles::begin(shard)` before the copy and `end(shard)` when the answer is made. Both are no-ops by default.
  - Local copies count confirmations in flight per shard, and stamp `Held.touched` at `end`. A shard never touched in this process counts from the node's start, so a restarted node waits one window before it sheds.
  - Shedding skips any shard with a confirmation in flight. `begin` and the shed's check run under the same pins lock. A copy that starts after a shed pins afresh. A set shed during a copy still answers `Busy` through `kept`.
- `LocalCopies::shed_one(idle, now, since) -> Option<Shed{shard, freed}>`:
  1. Under the named and pins locks, pick from the shards idle past the window with no confirmation in flight. Rank by the bytes the shed frees (extents no other name keeps), then by the entries its sets store (the pins' share), then by oldest touched, then by name.
  2. Remove its pin log as `drop_below` does. If the removal fails, delete nothing, count a failure and stop. (`release_held` ignores that error; a review found it.)
  3. Unname it and delete the extents no other name keeps.
  4. Count `shed` and `shed_bytes` in the local copies stats.
- `disk_shed::Shedder::tick`, called in follow.rs after the class is observed:
  - It acts at most once per settings poll interval, because the tick also runs on peer hints.
  - It does nothing unless the setting is on and the raw class, measured afresh, is `high` or `flood`.
  - It sheds one shard, re-measures, and repeats while the raw class stays `high` or `flood`, up to 16 shards a tick. It stops on raw use, not the class with hysteresis, so it does not over-shed while the class waits two reads to improve.
  - Disabled watermarks give the raw class `ok`, so nothing is shed.
- Holdings record: the name stays until the next restart reconcile, as with a writer's release. A drain's final reconcile removes only the shards it released. In hybrid a dead node's record is only cleared, so a stale name costs one pending entry and a clear. Lifting `ebs` must reconcile against `held_shards()` instead.
- Drain running at the same time: this is harmless. The drain reads `sets_from` empty for a shed shard and its release does nothing. One review asked to skip shedding while draining; the holder's local copies do not know the drain state, and nothing goes wrong either way, so it is left as is.
- An index enforcing its own gate (docs/specs/ebs-opt-in) is not special-cased: in hybrid its commits are in S3 either way. Its next publish asks holders again. If every holder is `high`, it may be re-pinned here and shed again after another idle window, a bounded loop.
- Lifting `ebs` (docs/specs/ebs-opt-in) must replace shedding with the copy-first walk for `ebs` indices. This is added to that spec's list.

## Acceptance criteria

- AC-1: `serverless.copies.shed_idle.enabled` defaults to true and `serverless.copies.shed_idle_after_millis` to 600000. Values below 75000, or that do not parse, are refused, and the minimum is held at least at the drain's barrier by a compile-time assert. Unit tests.
- AC-2: `shed_one` drops the shard idle past the window that frees the most bytes. Its pins, its pin log and the extents only it named are gone, and over a restart it is not held. Shards touched within the window, and shards with a confirmation in flight, are never chosen. With none qualifying, nothing changes. Unit test.
- AC-3: The idle clock is stamped when the answer is made, after the record write, not when the copy finished. A shard answered 1 s ago, or with a confirmation still in flight past the window, is not shed, even though it is the largest. A set shed during a copy answers `Busy`, not `Confirmed`. Unit tests (holder and local copies).
- AC-4: A failed pin-log removal deletes nothing and leaves the shard held. Unit test.
- AC-5: An extent another held shard or a reader's named copy keeps is not deleted by a shed, and such a shard ranks after one whose bytes are its own. Unit test.
- AC-6: The tick sheds only while the raw class is `high` or `flood`, stops once it is below, sheds at most 16 a tick and acts at most once per interval, and does nothing when the setting is off or the watermarks are disabled. Unit tests over the tick's seam.
- AC-7: After a shed, the holder answers an increment over the shed set with `NeedWhole`, and a whole copy confirms again. Unit test.
- AC-8: `shed` and `shed_bytes` appear in the node stats' local copies section. A shed makes no S3 or state-store request. Unit test.
- AC-9: The affected booted suites pass (ebs_copy_confirm_boot, ebs_publish_after_copies_boot, ebs_drain_boot, ebs_disk_class_boot).

## Risks

- A shard idle for 10 min that gets one search loses its warm copy when shed, and that search reads from S3 or a peer. This happens only past the high mark, where stock would move the shard too.
- Ranking by bytes freed gives up the costliest warm copies first, but frees the most with the fewest copies lost.
- Unlinked files a reader still has open free no space until they are closed. Re-measuring may then shed up to 16 shards a tick for little gain. The 16 cap bounds it.
- Space taken by the reader cache rather than pins is not shed here. It is already evictable and bounded by `OSS_LOCAL_COPY_BYTES`.

## Decisions while building

- The switch is on by default without a measurement. It only acts past the high watermark, where stock relocates shards too, and turning it off leaves a node full of idle pins stuck at flood stage. One code review asked for this to be recorded as a decision.
- Two code reviews found no code bug. They asked for a reader-kept extent case, a request count and the compatibility note, which were added. A booted test of the poll wiring is left out because it would wait out the 75 s minimum.
