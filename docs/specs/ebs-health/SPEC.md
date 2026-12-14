# Health of `ebs` indices

Status: decided on 2026-12-14 after two independent design reviews that agreed on every question (no tie-break). Takes up what [ebs-accept](../ebs-accept/SPEC.md) left for later: the count of `ebs` indices (E1, EA-i), red when a commit has no copy anywhere (E6, the V4 deviation), and the colour while a writer's quorum epoch is degraded ([ebs-zone-loss-writes](../ebs-zone-loss-writes/SPEC.md) Z5).

## Facts

- Health is judged in `oss_coordinator::cluster::health`. Red means a shard head could not be read. Yellow means a live writer's lease names shards held back short of copies (`copies_short`). Index-scoped health reads the descriptor and one head per shard. Cluster-scoped health reads no index, only the leases the membership already holds.
- A hybrid shard with a readable head can always be served: the bucket keeps its commits. An `ebs` shard can be served only while some live node keeps its commit.
- The manifest names the holders a publish's gate confirmed (ADR 0907). It does not name copies made later by repair, drain or spares, and a named holder can have lost its copy (a restart without copies, a shed). So judging from the manifest's names and live leases is wrong both ways, and it costs a GET a shard each poll.
- The repair walk (EA-v) is the one place that asks every candidate for a lost line's copy. It already counts `ebs_waiting` (lines kept past the grace) in node stats.
- A writer that takes over an `ebs` shard whose commit no node keeps is refused before it takes the head (`keep_taken`). That is the write refusal E6 asks for; no second refusal path is needed.
- Leases are at most `MAX_LEASE_BYTES` (2,048). `copies_short` is written last, only when non-zero, and cut to fit.

## Decisions

- **D1, red from what the repair walk finds, not from a per-shard read.** A walking node that finds no candidate keeping a line of an `ebs` index (every candidate answered that it has no copy, `NoSource` or `NoPeerCopy`; a busy, cooling or expired answer never counts) on two walks in a row names that index as lost in its lease. Index-scoped health turns red when a live lease names the index's uuid as lost (the uuid it already read from the descriptor); cluster-scoped health turns red when any live lease names a lost shard. Report only: writes are already refused where it matters (D-facts). Rejected: reading each `ebs` shard's manifest (wrong both ways, a GET a shard a poll); no red at all (stock's red means data is unavailable).
- **D2, yellow for `ebs` lines waiting for copies.** The same walk names the `ebs` indices with lines waiting for copies (`ebs_waiting`, those still in their grace included, as stock is yellow through a delayed allocation) as waiting; index and cluster health turn yellow for them. This covers an idle `ebs` shard under its copies, which `copies_short` misses because no writer publishes.
- **D3, yellow while a writer's quorum epoch is degraded.** A writer whose open quorum epoch has both peers in one zone says so in its lease (`degraded`). Cluster health is yellow while any live lease says so; index health is yellow when a shard's owner says so (as `copies_short` is attributed to owners). Stock with forced awareness is yellow when one zone holds every copy; `wait_for_status=green` waits through a zone loss as it does there. Cleared by the return to three zones (Z4). No switch: it reports what is true.
- **D4, presence of `ebs` indices from leases.** Each node with local copies says in its lease how many `ebs` indices it keeps copies of, and up to 8 of their uuids. Cluster health shows `ebs_indices_present` and `ebs_indices_at_least` (the largest count a lease gives, which is a lower bound) at no request cost; index-scoped health shows each index's `storage_mode`. Deviation from E1: the exact count is not given. Rejected: listing descriptors (a LIST per health call at scale) and a counter register (a contended key that drifts on a crash between the descriptor and the counter write).
- **D5, one lease field, cut to fit.** The node's lease carries `ebs`, written after `copies_short`, only when something is set, read leniently (an unknown shape reads as none; the Java skips it): `{"lost":{"shards":n,"uuids":[..]},"waiting":{..},"held":{"indices":n,"uuids":[..]},"degraded":true}`, each list at most 8 uuids. To fit `MAX_LEASE_BYTES` the cuts go: `held` uuids, `waiting` uuids, `held`, `waiting`, then `copies_short` as today; `lost` and `degraded` are never cut before those.
- **D6, cost.** No new request: every input is a lease the membership already holds. A health call's requests are unchanged for every index and for the cluster. Lease bytes grow only on nodes with something to say.

## Risks recorded

- If the walking node dies, its `lost` entry goes with its lease until another node walks the pending line (a walk tick plus a lease period).
- A lost line whose copy comes back (a holder restarts with its disk) stays named until the entry's next walk, which may be up to the backoff's 10 minutes later.
- A shard whose every copy is lost while no node walks it (no lost node record names it) is not seen as red; reads still answer 503.

## Acceptance criteria

- AC-1: a lease with the `ebs` field reads back what was written; one without it is byte-identical to before; unknown shapes read as none; at `MAX_LEASE_BYTES` the cut order of D5 holds.
- AC-2: health turns red for an index a live lease names as lost and stays green for a hybrid index; cluster health is red when any live lease names a lost shard; an expired lease counts for nothing.
- AC-3: yellow for an index a live lease names as waiting, or whose shard owner says `degraded`; cluster yellow for either; red wins over yellow.
- AC-4: cluster health shows `ebs_indices_present` and `ebs_indices_at_least` from the leases; index-scoped health shows `storage_mode`.
- AC-5: a health call's state and object-store requests are unchanged by this (metered, index-scoped and cluster-scoped).
- AC-6: the repair walk names an `ebs` index as lost only after two walks in a row in which no candidate kept the line, never for busy or expired answers, and as waiting while its lines wait for copies; both clear once the line is copied or the index is gone.
- AC-7: a writer's lease says `degraded` while its open epoch is degraded and not once it returns to three zones.
- AC-8: a node keeping copies of `ebs` indices says how many in its lease.
- AC-9: booted, three zones: with the writer and every holder of an `ebs` shard stopped and no segment object in the bucket, index and cluster health turn red after the walks; a write is refused with 503 and no head is taken.

## Sub-slices

- H-a: the lease field (`oss_format`), health judging and rendering (AC-1 to AC-5).
- H-b: what sets it: the writer's degraded flag, the held count, the walk's lost and waiting (AC-6 to AC-8).
- H-c: booted test (AC-9).

## As built

- H-a: `oss_format` `EbsHealth` and `EbsNamed` in crates/format/src/node_lease/ebs.rs (the lease's field parsing moved to node_lease/fields.rs); `oss_coordinator::cluster::health::compute_with_ebs`; the node's health route reads the leases through health_route/ebs.rs and writes `storage_mode` through health_route/index_render.rs. Index scope: the `ebs` flag from the descriptor the route already reads.
- H-b: a copy gate's round remembers whether every holder it asked answered that no source had the files and none confirmed (copy_gate/found_none.rs; a busy, refused, expired or stale answer says nothing); the repair's `GateCopy` then waits with reason `no_copy`. Each walk entry's memo keeps the shards waiting and the ones with no copy (ebs_repair/lines.rs); a shard with no copy on this walk and the one before is lost. `Repair::ebs_lines` sums the entries this node coordinates; an entry another node wins, or that ends, drops out. The settings poll (10 s) puts the walk's lost and waiting, the held indices (`LocalCopies::on_disks_indices`) and the quorum log's `degraded` into `LoadReport::ebs`, stamped at each lease renewal. "Every candidate" is every holder the repair's gate asked in its two rounds; with more live nodes than that, a line is lost when those asked had no source.
- A lease that fits without the field always fits: after `copies_short` and the quorum flag go, `lost`'s uuids go, then the whole field (`EbsHealth::last_cuts`). A part naming more than 8 indices names none (read as every `ebs` index), when written and when read.
- The repair's tick leaves the summed lines in a snapshot of their own; the settings poll reads that, never the repair's state lock (held across the tick's requests).
- Waiting names only lines whose index is known to be on node disks: unnamed lines and lines whose index could not be read are counted in `ebs_waiting` stats but name no index, as they may be hybrid.
- Index-scoped health writes `storage_mode` only for `ebs` indices (deviation from D4's wording: a hybrid index's answer is unchanged).
- Red therefore needs two walks of the entry, the second after the walk's backoff (10 s doubling to 10 minutes).

## Design reviews

Two reviews, each briefed with the code and four questions (Q1 red, Q2 cluster scope, Q3 degraded colour, Q4 the count), agreed: Q1 red from a bounded lease field set by the repair walk, report only, the take's refusal pinned by a test (both rejected the manifest read: repair and spare copies are not named in it, and a named holder can have lost its copy); Q2 leases only; Q3 yellow through a lease flag, no switch; Q4 presence and a lower bound from leases, `storage_mode` per index, exact count a recorded deviation. One added two walks in a row before red; one added the held count from the node's holdings. Both: a new module beside `health_route/short.rs` (`health_route.rs` is near 500 lines).
