# Disk-aware holder placement

Status: decided 2026-12-08, after two design reviews and a tie-break. To be built in three parts: a, b and c.

## Problem

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) section 2: "Node attributes carried in membership records weight the rendezvous: free disk, drain, zone. Weights are quantised, with hysteresis, so drift does not move shards." Section 5 lists disk weights as the last part of slice 3, "required before any multi-node EBS run".

Today a holder is picked from `oss_cluster::copies::ranked` (crates/cluster/src/copies/ranking.rs). That is the reader rendezvous (`placement::readers_for`, search role, slow-start ramp) cut at 4x the most asked, widened for zones. The same ranking feeds `peer_candidates` for readers. A full holder answers `NoRoom` (crates/transport/src/actions/copy_confirm.rs). The gate then substitutes the next ranked node and cools the full one for 5 s, so a full node is asked again on every publish after its cooldown. Nothing steers new holders away from a filling node, and nothing moves held shards off a node past a high mark. A node's held bytes are bounded by local copies' own caps: env `OSS_LOCAL_COPY_BYTES` and `_MAX_EXTENTS`, with pins at most 70% of extents. They are not bounded by the filesystem's free space.

Constraints:
- Placement must stay identical on every node from the same leases.
- `owner` and `readers_for` are shared with the Java shell, and hybrid mode runs a mixed fleet. Only the holder ranking is Rust-only (EBS mode rules out Java).
- A lease is at most 2048 bytes, and Java ignores unknown fields.
- A ranking change makes the gate ask a different holder, which means a whole new copy, and the old pins linger until drain or repair releases them. So churn costs S3 GETs (hybrid) or cross-AZ bytes (EBS-only).
- Settings are persisted, and stock names are reused where they fit. Stock `cluster.routing.allocation.disk.watermark.{low,high,flood_stage}` (defaults 85%, 90%, 95% used) and `cluster.routing.allocation.disk.threshold_enabled` (default true).

## Options

### What a node advertises

- L1. A disk class in its lease (`ok`, `low`, `high`, `flood`): the worst of filesystem use (statvfs on the copy dir) and local-copies use (bytes against `OSS_LOCAL_COPY_BYTES`, pinned extents against their share), against the stock watermarks, with hysteresis. It is re-read at each lease renewal, and a class changes only past the mark plus or minus 2 percentage points. One byte field.
- L2. Free bytes and total bytes, quantised to powers of two, for capacity-weighted rendezvous.

### How the holder ranking uses it

- R1. Tiers. A stable partition of the existing ranking: `ok` nodes first, then `low`, then `high`. `flood` nodes are never asked. Rendezvous order holds within a tier. A node changing tier moves only shards whose picks cross it.
- R2. Weighted rendezvous (logarithmic method, score = -w / ln(u)) by free bytes. Holders are spread by capacity, but every free-space step moves some shards.
- R3. Sticky picks. The gate prefers the holders already confirmed for the shard's current set (its plan memory), as long as they are live, in the search role and not `high` or `flood`. The ranking only places new picks. Tier changes and ramps then move nothing that already holds.

### Past the high mark

- H1. Nothing beyond R1: a `high` node gets no new shards unless no other node fits, and keeps its old ones.
- H2. Partial evacuation. A `high` node moves held shards off, oldest-named first, using the drain machinery (`ebs_drain`), until it is under the low mark. Pins are released only after the copy count is met elsewhere.
- H3. `flood`. The confirm answers `NoRoom` without a copy (as now when the caps are hit). The gate drops the node from the ranking at once, not after the 5 s cooldown.

## Decision

Build L1 + R1, with tiers set by the reviews, + H3 + a let-go step. Defer L2 and R2 (each free-space step reshuffles shards fleet-wide), R3 and H2.

- **R3 is rejected** because readers' `peer_candidates` cannot see the gate's memory, and that memory is lost on a writer restart.
- **H2 waits for the override-set ADR.** The drain barrier needs 75 s of node-wide quiet and a dropped search role, so it cannot be reused for a partial move.

### Tier at `low`

The two reviews split on this, and the tie-break decided it: `ok` and `low` rank the same, and `low` is published for stats only.

- `high` ranks last but can still be picked.
- `flood` is never a new pick.
- The tier sorts before the 4x cut in every shard's ranking at once, so a tier at 85% would drop a node in all its shards in one renewal: a burst of whole copies, while the node's own pins stay.

### Hysteresis

The two reviews split on this too; the tie-break decided it.

- A class gets worse at once.
- It gets better only after 2 renewals in a row below the next mark down: below low to leave `high`, below high to leave `flood`.
- The marks set the band (5 points at the defaults).
- The `flood` refusal is checked on each request from the filesystem as well, so a stale lease never lets a GET through.

### Let go

The two reviews split on this; the tie-break chose to build it now. The reason is that `ShardPins::release_below(g)` always keeps the newest set below `g`, so no existing request frees a demoted holder's last set. A `flood` node is never asked again, so without a release it would stay full forever.

- After its own swap of (t, N) has definitely succeeded, the writer's gate sends one release to each holder it remembers but did not ask at N, then forgets it. A swap with an unknown outcome sends nothing.
- The holder drops sets with generation < N, and only those. No set below N can count once (t, N) is published.
- On the wire, the release is a new confirm flag, `FLAG_RELEASE = 4`. It carries the published key (t, N), no base and no files. The flag combined with `FLAG_OVER`, or with files, is malformed.
- The current holders reject unknown flags as malformed, so a mixed fleet fails safe as a no-op.
- The release is applied before the flood, ownership and lease checks. `Op::Release(g)` keeps the newest set, so it cannot be reused; the log is rewritten as a snapshot instead (see Decisions while building).
- The writer ignores the answer and never retries. A writer restart can leak a set until per-node GC (ADR 0900, slice 6).

### What a node measures

- The worst of the following, measured at each settings read (10 s by default); the lease says the latest class at its next renewal, and the hysteresis counts reads:
  - filesystem use of the copy directory (statvfs);
  - pinned bytes against the local-copies byte cap;
  - pinned extents against their 70% share.
- The evictable reader cache is not counted: its bytes on disk count as free filesystem space. A full cache with no pins is `ok`.
- A byte watermark is past when free bytes are strictly below it, as in stock. A percentage is past at the mark (90% used is `high`).
- A read counts towards an improvement at most once per settings poll interval, so the extra reads that settings hints trigger do not shorten the two-read wait. The first lease a node enrols with already carries the class.
- Stock watermarks take percentages, ratios, or absolute free bytes. Absolute values apply to the filesystem only.
- `cluster.routing.allocation.disk.threshold_enabled: false` makes every class `ok`.

### Lease field

- `"disk": 1|2|3` for low, high and flood, written only when not `ok`. A lease that says nothing stays byte-identical to today's.
- It is written before `copies_short`, so cutting that field never cuts it.
- An unknown value reads as `high`.

## Parts

- **a.** Watermark settings (persisted, dynamic, stock names and defaults), the pure class function with its hysteresis, the measure (statvfs and pinned counts), and the lease field. No ranking change.
- **b.** The holder ranking tiers (a Rust-only variant of `readers_for_at`, tier in the sort key before the cut), `flood` left out of new picks, the `flood` refusal before any GET with pins unchanged, and ENOSPC answering `NoRoom`.
- **c.** Let go: the wire flag, the holder handling, the pin log rewritten, and the gate's send after a swap.

## Decisions while building

- Part b, readers' peers. Ranking a `flood` node with `high` ones in the readers' order would let the readers' zone picks drift from the gate's, so a holder the gate asks could fall out of `peer_candidates` (docs/specs/ebs-peer-reads AC-1). Instead, readers ask the gate's holders first; then, while any live node's class is `high` or `flood`, the holders the gate would ask with no tiers, where a demoted holder that still keeps its sets ranks as it was; then the next two of the gate's own ranking, where its substitutes come from (a code review: an untiered tail missed them). When every node is `ok` or `low`, this is today's list.
- Part b, flood refusal. The per-request check reads the filesystem alone. The pins' share is left to the pins' own cap, so an increment that fits is still taken by a holder whose lease says `flood` for its pins (the gate no longer picks it as a new holder, but asks it again while it holds).
- Part b, ENOSPC. The filesystem store maps a full disk to "unavailable", shared with every fs-store caller. The holder reads a failed copy while the filesystem has fewer bytes free than the extent as no room (make room, try once more, then `NoRoom`). A source failure on a nearly full disk costs one eviction and one more GET; a real ENOSPC while free space reads above the extent stays a failed copy, which the gate also substitutes. The unit test fakes the free space and fails a GET; no test fills a real filesystem.
- Part c, who is released. The gate notes every holder it asks for a key, across both rounds. After the swap of that key applied, it releases each remembered holder that neither confirmed that key nor was asked for it: a holder asked and refusing (busy, timed out) keeps its sets, since it may confirm the next commit as an increment. A holder past the remembered bound (twice the rule's asked) or with no live lease is never released (left to per-node GC or repair).
- Part c, cost. Releases go out on the publishing thread right after the swap, each taking a call slot, all of them within one shared 250 ms wait (a code review: one wait each added up to 1.5 s); they happen only when the asked set changed. The answer is not read and nothing is retried. No S3 request.
- Part c, holder. A release is applied before the draining, ownership and lease checks, and without the flood check (that sits in the copy path). Its log is rewritten as a snapshot of the sets kept (or removed when none is left) and fsynced under the pins' locks before any file is deleted, so a crash never finds the sets on disk without their files. Both code reviews found that a new pin-log op would make an older binary cut the log there and lose the sets confirmed after it, so the release adds no op: the snapshot is written in frames every binary reads. Pins left empty forget the last generation seen, so a late request below the release is taken rather than refused stale; it cannot count and is let go by a later request. A shard left with no set is no longer held, but its name stays in the holdings record until the next restart reconciles it (repair errs towards more). A holder answers a release with its process id, which the writer ignores.
- Part c, compatibility. A holder older than this rejects the flag as malformed, so a release to it is a no-op. The pin log format is unchanged.
- Part b, tests. Unit tests turn the watermarks off unless they set them, and the booted EBS suites seed `threshold_enabled: false`, since the host's own disk may be past stock's marks (the cloud sandbox reads 97% used).

## Acceptance criteria

- AC-1: The settings `cluster.routing.allocation.disk.watermark.low`, `.high` and `.flood_stage` (defaults 85%, 90%, 95%) and `cluster.routing.allocation.disk.threshold_enabled` (default true) are persisted and dynamic. A PUT with low > high, high > flood_stage, or percentages mixed with byte values is refused with 400. Unit and route tests.
- AC-2: The class function is pure and table-tested over percentages, ratios and byte values. A rising use is classed at once. Readings 89.9, 90, 87, 85.1, 84.9, 84.9 (marks 85/90/95) give low, high, high, high, high, ok. Readings swinging between 89% and 91% for 100 reads change the class once, into high, and then hold it. A full cache with no pins is `ok`. `threshold_enabled: false` gives `ok`.
- AC-3: A lease with no `disk` encodes byte-identically to today's (existing fixtures unchanged). Each class round-trips. An unknown value parses as `high`. The largest lease, with `copies_short` cut, keeps `disk` and stays within 2048 bytes.
- AC-4: A booted node advertises its class in its lease after a renewal, under seeded watermarks its real disk is past, and goes back to ok when the switch is turned off. Booted test.
- AC-5: With every node `ok` (or `low`), `ranked` and `peer_candidates` equal today's output on random fleets. Property test.
- AC-6: Flipping one node to `high` changes `holders_to_ask` only for shards whose asked set held it (1,000 shards). A `high` node is still asked when only it can meet the zone rule. A cut where every node is `high` still reaches an `ok` node beyond the cut. Unit tests.
- AC-7: A `flood` node is never a new pick. It stays in `peer_candidates` for readers. When only `flood` nodes could meet the rule, the gate is short, not blocked. Unit tests.
- AC-8: A holder whose filesystem is past flood stage answers `NoRoom` with no GET and its pins unchanged. ENOSPC during a copy answers `NoRoom`. Unit tests.
- AC-9: After a swap of (t, N) succeeds, each remembered holder not asked at N gets exactly one release, and none goes out while the asked set is stable or after an ambiguous swap. Gate unit tests.
- AC-10: A release at N drops every set below N, including the newest kept one, keeps N and above, and survives a restart through the pin log. A release combined with Over or files is malformed. A release is applied even when the holder is at flood stage. Unit tests.
- AC-11: `cargo test -p oss-node --all-features --test ebs_copy_confirm_boot --test ebs_publish_after_copies_boot --test ebs_peer_reads_boot --test ebs_opt_in_boot --test ebs_confirm_timeout_boot --test ebs_drain_boot --test ebs_repair_boot` passes.

## Risks

- A holder picked while another node was `high` stops being a reader candidate once that node recovers, unless it is in the tail of two; readers then read S3 until part c's release or the next copy. A cost in GETs, not in correctness.

- A whole zone turning `high` sends cross-AZ copies as a burst.
- Idle shards never re-pick holders, so the ranking can name nodes that hold nothing. Readers then miss and fall back.
- Flapping near a mark costs one whole copy for each shard held. The 5-point band and the 2-renewal rule are the only guard.
- The ranking already reads the wall clock for the ramp, so placement is identical across nodes only up to clock skew while a node ramps.
- A writer restart leaks the releases it would have sent, until per-node GC.
