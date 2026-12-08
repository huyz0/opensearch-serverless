# Repair of a lost holder

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3, part 4 ("A lost node is repaired from its holdings record"). Parts 1 to 3 are [ebs-holdings](../ebs-holdings/SPEC.md), [ebs-copy-confirm](../ebs-copy-confirm/SPEC.md) and [ebs-drain](../ebs-drain/SPEC.md); the knobs are [ebs-settings](../ebs-settings/SPEC.md).

Huy (2026-12-07): a shard below its minimum copies (`index.serverless.copies.min`, else `serverless.copies.min`, in `min_zones` zones) is copied back up after a grace period once a holder's lease lapses. In EBS-only mode that is the durability guarantee. In the S3-backed (hybrid) mode, the only mode built today, it is best effort: warm local copies for latency and availability, paced so their GETs stay within the S3 cost budget, and skipping idle shards.

A drain (part 3) covers a holder that leaves on purpose. Repair covers one that does not: a crash, a lost instance, a lost zone.

## Today

- A holder records each shard it confirms in its holdings record (`cluster/holdings/v2/<node>/{owner,0000..1023}`), keyed by node id, owned by one process (the owner register names its ephemeral id). Record names are `<uuid>/<n>`; no index name.
- `Holdings::read` visits every name (1,024 register reads); `Holdings::clear(dead, repaired)` deletes the owner register first, then each chunk whose names are all repaired, and deletes nothing while another process owns the record.
- The drain's per-shard step (`ebs_drain`: look at the descriptor and register, `ShardGate::keep` over the published key with the writer copy, re-read, done) asks holders to confirm a shard's current commit until the rule holds without the drainer. `copies::enough_with` counts holders only by live leases, so a dead holder never counts.
- A dead lease that names no write-log epochs is pruned from the members index after 10 lease lifetimes (`DEAD_LEASE_PRUNE_TTLS`, 10 min at the defaults). Holder leases carry no mark that they hold copies.
- Holder copies are not read by anyone yet: routing reads to a holder and peer read-through are part 5. In hybrid mode a repaired copy is warm only for a reader that later opens the shard on that node.

## Design questions (for review)

**Q1. Who repairs, and how it learns of a lost holder.**
- (a) The rendezvous winner, over live holders (copy confirm on, `search` role, not draining), for the dead node's id, as the ADR says. A holder's lease carries a role `holder`, so a refresh reports dead holders as it reports dead nodes with epochs, from leases it already reads, and the prune keeps a dead `holder` lease (as it keeps one naming epochs) until repair takes the role off by a swap of that lease once the record is cleared. A holder whose node id comes back live (a restart) is not repaired: the new process claims its record and reconciles.
- (b) Every live holder probes the owner register of each node that left (one GET a departed node a refresh), with no lease mark: a node pruned before anyone probes is never repaired, and a coordinator that starts late misses departures it never saw.

**Q2. The grace period.** Stock's `index.unassigned.node_left.delayed_timeout` (default 1m, cluster default `cluster.routing.allocation.unassigned.node_left.delayed_timeout`), counted from the lease's expiry.
- (a) Per shard: read the record once the lease is dead, and copy each shard only once its index's timeout has passed (the descriptor the step reads anyway names it).
- (b) One grace per node: the cluster default only.

**Q3. Index names.** The step reads the descriptor and register by index name; a record names only `<uuid>/<n>`.
- (a) The holder records `<uuid>/<n> <index>` (index names hold no space) once it learns the name (the confirm request's `NAMED` field); a name learnt later rewrites the entry at the next reconcile. A record name without one waits as `unknown_index`. Bytes on the record change: holdings is Rust-only (the Java never reads `cluster/holdings/`), and the branch has no deployed records, so `v2` keys stay, parsing both forms.
- (b) A uuid-to-name lookup: no such index exists; building one is a register a create and a delete, against the S3 cost rule.

**Q4. What a shard's repair does.** The drain's step reused with the dead node as the one that never counts: for each record name, read the descriptor and the register (gone: done, counted repaired; bucketed, restoring, unreadable: wait), then `ShardGate::keep` asks holders across zones over the published key, whole lists, until `enough_with` holds (the dead holder's lease is not live, so it never counts). Re-read the register; stable means repaired. Then `Holdings::clear(dead, repaired)`; once nothing is kept, swap the dead lease to drop `holder`, so the prune can take it.

**Q5. Hybrid mode: best effort and S3 cost.**
- Counting: S3 counts as the writer's one copy (`WriterCopy::Regional`, as the drain), so the rule asks `min - 1` holders; with the default 2, one warm copy.
- Idle shards: skip a shard whose register has not moved for `serverless.copies.repair.idle_after` (new, dynamic, default 1h, `-1` repairs every shard), read from the register the step reads anyway. Its copy is made when a reader opens it (part 5) or at its next publish (the writer's gate asks then).
- Pace: holder copies already run at `indices.replication.max_bytes_per_sec` (else the recovery rate) on the holder; a repair walk is `node_concurrent_recoveries` shards wide (the drain's walk width). Requests: each extent copied is one GET per 8 MiB part, so the byte pace bounds the GET rate (about 16 GETs/s at 128 MiB/s). No separate GET budget unless the reviews want one.
- A switch: `serverless.copies.repair` (`off`, `hybrid`; default `off` until part 5 routes reads to holders, since a warm copy nobody reads is cost with no benefit). EBS-only mode, when built, repairs always.

**Q6. Revival, races and restarts.**
- The dead node restarts within or after the grace: its new process claims the record, so `clear` answers `live` and repair stops; copies made meanwhile are extra (released by later pins or GC).
- The coordinator dies or loses the rendezvous: the next winner starts again from the record (copies already made are found confirmed, so the cost is the reads).
- Two coordinators for a moment: both ask holders; holders pin idempotently; `clear` is conditional. Safe, at worst double reads.
- A second holder dies during repair: it is its own repair.

## Decision

Two design reviews, then a tie-break on Q1 and Q5 (majority with the tie-break); Q2 to Q4 and Q6 agreed. Reasons in brief after each point.

- **Q1, discovery: P, a pending register, no lease role.** The refresh already re-reads every dead lease not yet pruned (10 lifetimes); it reports them (a `Member` outcome in place of `Kept`) at no extra request. For each dead node id, the rendezvous winner over live holders reads that node's holdings owner register once per (node, dead ephemeral): absent, nothing to repair; naming another ephemeral, the node restarted, nothing to repair; naming the dead ephemeral, it adds `(node, ephemeral, dead since)` to the register `cluster/holdings/pending` by conditional swap. Repair is driven from that register, read at a coordinator's start and when a dead lease is first seen, and an entry is removed by swap when its repair ends. Cost: one owner read and one swap a death, one swap a completion, nothing while no holder dies. The role was rejected: a kept dead lease is re-read by every node on every refresh until repair ends, which can be never (repair off, a shard waiting), so requests would grow with time; and the Java prune would disagree with it. Limit, documented: a death no live holder sees within the prune window (every holder down for 10 minutes) is missed; in hybrid mode S3 holds the data, and the orphaned record costs storage, no requests.
- **Q2, grace: the cluster default first, then per index.** Wait `cluster.routing.allocation.unassigned.node_left.delayed_timeout`'s value, if stock names it (else `index.unassigned.node_left.delayed_timeout`'s default, 1m) from the lease's expiry, then read the node's lease once: a lease naming a new ephemeral id is a revival (stop); a lease still dead or gone (pruned) is dead. Only then is the record read. Where shards are copied (EBS-only), a shard whose index's timeout is longer waits further; a shorter one is clamped to the default (deviation).
- **Q3, index names in records: deferred to EBS-only.** Both reviews chose names in records, and listed what it takes (key-only hashing and matching, a refused duplicate key, names in `reconcile`'s input, a uuid without spaces, `index_name` required on confirm). Only the active walk needs them, and under Q5 that walk is EBS-only's, so they are built with it.
- **Q4, the step: the drain's core factored out, not `Evacuation`.** Look, `keep` over the published key, re-look, shared; without the barrier, `release_held`, the drainer's own kept sets or its reconcile. The dead node id is excluded from the holders asked and counted explicitly, and only this walk's confirmations count. Built with EBS-only's walk.
- **Q5, hybrid mode: no active copying now (G).** The writer's gate (`observe` or `enforce`) asks for the rule's copies at every publish and never counts a dead lease, so an active shard regains its warm copy at its next publish, paced by writes, and an idle shard costs nothing: the best effort Huy asked for, within the S3 cost rule. An idle skip has no cheap clock (the commit register carries no time; an age costs a HEAD a shard), and a warm copy nobody reads (holder reads are part 5) is cost with no benefit. So in hybrid mode repair clears the dead node's record after the grace. The active walk is built for EBS-only mode, where it is the guarantee, and offered for hybrid behind a switch once part 5 routes reads to holders.
- **Q6, races: agreed, with a fix to `Holdings::clear`.** A revived process can claim the record after `clear` deleted the owner register and rewrite a chunk under its own name; `clear` must then not delete it. `clear` deletes chunks the dead process wrote last (or empty ones), and another process's chunk only while nobody has claimed since (AC-1), and runs only after the lease read of Q2 found the node dead.
- **From the build's reviews:** a node whose view comes from a peer (`serverless.lease.peer_view`) learns only dead leases naming write-log epochs, so the repair coordinator takes its dead leases from a refresh of its own (4c); a death replaces a node's pending entry whenever the owner probe found another process (no clock comparison); a lease missing from one refresh (unreadable) is not a revival.
- **Added:** a repair status in node stats (pending entries, cleared, kept, waiting reasons); many deaths at once (a zone) spread by rendezvous per dead id, the pending register swapped with retries (one swap a death, the register bounded: past its bound the oldest entries wait in the refresh's view and are added later).

## Build order

- 4a: `Holdings::clear` deletes only the dead process's chunks; tests of the revival race.
- 4b: dead leases from the refresh; the pending register (`oss_format` bytes, `oss_cluster` add/remove/read by swap); the rendezvous winner; the grace and the lease read.
- 4c: hybrid repair = clear after the grace, behind the copy-confirm holder switch (a fleet with no holders has no records); node stats; a booted two-node test (a holder killed, its record cleared after the grace, a revived holder's record kept).
- EBS-only slice: index names in records, the active walk (Q3, Q4, per-index grace).

## Acceptance criteria

- AC-1: `Holdings::clear(dead, repaired)` deletes an empty chunk, a repaired chunk whose owner line names `dead`, and a repaired chunk another process wrote only while the owner register, read again after that chunk, is absent (an older process's chunk left when `dead` died before its reconcile; one owner read more each); a chunk a revived process took over after the owner delete is kept and reported `kept`.
- AC-2: A refresh reports each listed, unpruned dead lease (node id, ephemeral, expiry) without another request.
- AC-3: The pending register holds at most a bounded number of `(node, ephemeral, dead since)` entries; add and remove are conditional swaps retried on conflict; bytes refuse duplicates and bad ids.
- AC-4: Only the rendezvous winner over live holders for a dead node id probes its owner register, once per (node, ephemeral); an absent record or another ephemeral adds nothing.
- AC-5: Repair of an entry waits the grace from the lease's expiry, reads the lease once, stops on a revival, else (hybrid) clears the record and removes the entry; a pruned lease counts as dead.
- AC-6: Node stats show the pending entries this node coordinates, cleared and kept counts.
- AC-7: Booted: a holder's process lost, its record cleared after the grace by another holder; a holder restarted within the grace keeps its record.

## Deviations in the build (4c)

- **The grace** is stock's cluster key `cluster.routing.allocation.unassigned.node_left.delayed_timeout` (1m; stock reads it when an index sets no `index.unassigned.node_left.delayed_timeout`), followed from the cluster register and read at each tick. The index key is not read in hybrid mode (a record names shards, not indices).
- **Where it runs:** on every node with the holder switch (`serverless.copies.holder.enabled`) and a local copies directory, a tick each lease refresh period, on a thread of its own. The winner is chosen over the live leases with the `search` role (a holder's capability is not on its lease), so in a fleet where some search nodes run no repair (no local copies directory), the deaths those nodes would win wait; in hybrid mode the object store holds the data, and the waiting record costs storage only. Documented risk until a holder mark is on leases.
- **Retries (from the build's reviews):** a failed lease read or clear of an entry waits 10 s, doubling to 10 min; an entry ended whose removal failed is only removed again (no second lease read or clear); a departed node whose lease or owner read, or whose add, failed is tried again at later ticks until settled; entries the full register refused are tried again only once the register was seen with room (this node removed an entry, or read it below its bound), and dropped once their node is live or another node wins them; an add answered `Present` (a lost answer, or a peer with another view added it first) is coordinated as an add. A dead lease a refresh could not read once is probed again when it is back (one read an error).
- **A view taken from a peer** (`serverless.lease.peer_view`): in place of a refresh of its own, a node reads once the lease of each node that left its view without a dead lease in it (only the winner reads); a lease run out joins the dead list, a lease gone (a clean leave deleted it) with a record owner adds that owner as lost. One read a departure, nothing while the members stay.
- **A lease the view still lists after it ran out** (between refreshes, or under the heartbeat anchor, where the view keeps a crashed node's lease until its stamp lapses) counts as dead: no request.
- **When the register is read:** at start, when a dead lease is first seen, and when the live members change (a join or a leave can make this node the winner of an entry it never read): one read a member change a node.
- **A process holding the node's id in the view** (a restart, or the lost process back from a pause) ends the entry with no request. Otherwise **the lease read after the grace** finds a live process holding the node's id (any ephemeral, the lost one included, in case its process came back from a pause): the entry ends with nothing deleted. A `clear` that finds another process owning the record ends it the same way.
- **Stats:** `GET /_nodes/stats/serverless_copies` carries `repair` {pending, coordinated, waiting, waiting_room, probed, added, cleared, revived, chunks_deleted, chunks_kept, errors}.

## Cost (to be measured in the build)

Hybrid, as decided: per death, one owner-register read, one pending swap, the lease read, the record read (1,024 GETs plus one a chunk past 64 KiB), `clear` (owner read and delete, a delete a chunk), one pending swap. The figures below are for EBS-only's walk.


Per lost holder: the record read once (1,024 GETs plus one per chunk past 64 KiB), for each shard a descriptor GET (cached) and a register GET a look (as the drain), the copies themselves (bytes paced), `clear` (owner read and delete, one delete a chunk), one lease swap. Nothing while no holder is lost. A refresh that finds dead holders costs nothing extra (leases it reads anyway).
