# 0113: Membership state moves between peers first; peer heartbeats and a lease anchor come second, behind stated guards

**Status:** Accepted for stage 1 after two independent reviews, 2026-12-03. Stage 1 built behind `serverless.lease.peer_view` (default on since 2026-12-18 after a third default-on review; off before), [spec](../specs/peer-view/SPEC.md) (both returned "accept with changes"; their changes are applied below). Stage 2 (sections 3 and 4) is **accepted as a direction only**: its guards are acceptance conditions, and its spec gets a fresh independent review before any code. Stage 2 is the "stage two" that [ADR 0105](0105-discovery-is-a-provider-with-s3-leases-and-kubernetes-built-in-and-a-plugin-point.md) section 6 left open.

## Context

Node leases are the one large steady cost of the metadata tier. Measured on the emulator with a simulated clock, one idle hour at the shipped timing (lifetime 60 s, renewal and refresh every 20 s), by a scratch test over `oss-cluster`'s lease test fleet (3, 100 and 400 `Membership`s on one emulator, 180 ticks of 20 s, the digest writer and the others counted apart; it lands as an ignored measurement with slice 1; provisional):

| Fleet N | PUT / node / min | GET / node / min, non-writer | Digest writer GET / min | Fleet PUT / GET per s |
|---|---|---|---|---|
| 3 | 4.0 | 5.98 | 15 | 0.2 / 0.45 |
| 100 | 3.03 | 5.98 | 306 | 5 / 15 |
| 400 | 3.01 | 5.98 | 1,206 | 20 / 60 |

A node pays 3 PUT (its renewal) and 6 GET (members index 3, lease digest 3) a minute. One node per cluster, the digest writer, pays `3 × (N + 2)` GET more and 3 digest PUT. Averaged over a cluster of 400 that is 3 PUT and 9 GET a node. At 10,000 nodes in clusters of a few hundred: **about 500 PUT/s and 1,500 GET/s for membership alone** (1,000 from the 6 GET a node, 500 from the writers).

Huy's bound: state, metadata and settings together stay just under 1% of S3 requests and CPU, and propagation stays robust and reliable. Stretching renewals alone fails (ADR 0105 section 6): at the same ratio a live node reads as expired, takers revoke it, Java peers call it dead.

What the code does today, checked by the reviewers against the tree, and which bounds the design:

- **Fencing never rests on the lease clock.** A lapsed or wrong holder loses on the conditional creates and swaps of the write log and shard heads. The fleet view is advisory.
- **A takeover waits twice for time.** `acquire_once` (`heads/store.rs`, `heads/bucket.rs`) first requires the shard head's own claim (`lease_expires_at_millis`, stamped once at the take with `lease_ttl_millis`) to have lapsed, and then calls `LivenessOracle::revoke`, which swaps a revoked copy only if the node's lease has expired. `EarlyRevoke` (ADR 0016) is the only path that revokes an unexpired lease (a port that refuses two connects). **Since 2026-12-09 the claim is a floor only while the owner's lease stands:** a lease already marked revoked (a verdict, `EarlyRevoke`) or superseded by a later process frees the shard at once (`LivenessOracle::is_revoked`, one memoised lease read), and the claim is never what fences the old owner (the head term and the log epoch fence do). Open item 1 below is answered this way.
- **Everything keyed to the lifetime** scales with it: `run_down` (a lease copy is reused until half a lifetime is left), the digest writer's cadence (`ttl / 3`), the dead-lease prune horizon (10 lifetimes), `drain_settle`, the skew margin (`ttl / 32`), and `EarlyRevoke`'s "renewed recently" test (`expires - ttl`).
- The lease and digest formats are byte-identical to the Java shell's, which reads them.

## Decision

Two stages. Stage 1 moves **state** between peers and changes no liveness rule. Stage 2 changes liveness and is held to the conditions in section 4.

### 1. Stage 1: the view is pulled from a peer, and S3 is the fallback

The lease, its renewal, its expiry and every liveness rule stay exactly as they are. What changes is where a node gets the fleet view each refresh.

- A new Rust-only action `internal:serverless/lease/view` returns the answering node's current view: the live leases it last assembled, as the digest encoding, with the **age of its last S3 read** (milliseconds, on the answerer's monotonic clock). The members index generation travels with it.
- At its refresh tick a node asks **one random live peer** first. It accepts the answer only when the age is at most half the refresh period (10 s at the shipped timing) and the index generation is not older than the one it holds. Otherwise it asks one more peer, then reads S3 as today (index, digest). A pulled view never carries a source age beyond the first read: age is the time since an S3 read, so views cannot pass stale state around in a ring.
- A node whose view was pulled does not read S3 at all that tick: no index GET, no digest GET, no lease GET.
- The digest writer keeps writing: a pulled view is built from leases that were read from S3 somewhere. If the writer's own view is pulled, it writes the digest it holds (the PUT is a swap of an unchanged-lineage digest) only when its S3-read age is under the period; otherwise it reads. In the steady state some node reads S3 about every 10 s and everyone else pulls; the **S3 read rate per cluster becomes `O(1)` per period instead of `O(N)`**, with the exact rate set by how often all asked peers hold views older than 10 s (to be measured, not assumed).
- A Java peer answers "no handler"; the sender treats that as "no answer" (a distinct error class) and tries another peer, so a mixed fleet only loses the saving.
- Trust: the action runs inside the signed transport domain like `announce` and `leave`; a pulled view is advisory exactly as the refreshed view is (nothing that decides ownership consults it: takeover reads the lease itself).
- Memory and CPU: one answer is at most `max_members × MAX_LEASE_BYTES` bytes, built from the already shared `Arc<[NodeLease]>` snapshot and encoded into a pooled buffer; at 400 nodes about 100 to 200 KB once a period a node, which is about 10 KB/s a node. Cross-AZ transfer is billed, so this is stated, not waved off: 10,000 nodes pulling about 150 KB each 20 s is about 75 MB/s fleet-wide, which at cross-AZ prices is more than the S3 GETs it replaces **unless the pull is zone-local**: a node asks a peer of its own zone first (the lease carries `zone`), and falls back across zones only after that. This is a condition of the slice, and the spec's acceptance criterion reports bytes and requests side by side.
- Setting: `serverless.lease.peer_view` (bool, cluster setting read at node start, default **off** until measured), with `serverless.lease.peer_view.max_age_millis` derived from the refresh period.

Expected effect on the steady table (to be measured in slice 1): non-writer GET from 6 to about 0.5 a minute; writer burst from `3N` to about `N / 10 s` only when it has to read, and amortized across the fleet; renewal PUTs unchanged at 3.

### 2. What Stage 1 does not claim

It does not touch the 3 renewal PUTs a node a minute (60% of the PUT bill and about 500 PUT/s at 10,000 nodes). Only Stage 2 does.

### 3. Stage 2: heartbeats carry liveness, the S3 lease is the anchor (direction)

With `serverless.lease.heartbeat` the lease is stamped with an **anchor** lifetime (default 5 min, not 15: the fallback for a dead node nobody judged is one anchor, and it must stay near today's order) and renewed every third of it, 0.6 PUT a node a minute (-80%). Liveness moves to a ring of signed heartbeats (`internal:serverless/lease/heartbeat`, the ring built from a **hash of the node id** and zone-aware from the lease's `zone`, k = 3, 5 s, monotonic clock, pooled connections, handled on a path the bulk and search pools cannot starve). A dead verdict revokes an unexpired lease with the `EarlyRevoke` swap through `LivenessOracle` (single-flight per `node#ephemeral`, bounded cache).

### 4. Conditions Stage 2 must meet before any code (each an acceptance criterion in its spec)

From the two reviews, none of which the earlier text met:

1. **The takeover floor.** State whether the shard head claim stays the floor of a takeover, and which lifetime heads stamp in heartbeat mode. A test: a lost host's shard is taken in under 20 s, or the claim is stated as the floor and the latency claim is dropped.
2. **Holder self-fencing.** A node's ownership validity is also bounded by a heartbeat answer on the monotonic clock, shorter than `suspect_after`; "you are not listed live" makes it re-read its lease and self-fence or re-enrol at once. `self_valid_at` alone (an anchor-long window) is not acceptable.
3. **No dependence on "a renewal in between wins".** With anchors the CAS rarely catches a false positive. Require agreement of at least 2 of the k watchers plus an indirect probe through at least 3 peers that are not the observer's ring neighbours, and say that a timeout verdict inverts `EarlyRevoke`'s "a timeout never revokes" with the reason.
4. **Partition and correlated failure.** An observer-local mass-suspicion guard (stand down when more than a small fraction of randomly sampled peers, not its watched ring, fail) and a revoke-rate cap that needs no coordination; tests at 60/40 and 90/10 partitions, a paused observer, and a rack-sized loss where watchers' predecessors die together. The self-isolation guard keys on a random non-ring sample plus S3, not on the predecessors.
5. **Reliable death propagation.** `revoke_dead` also removes the id from the members index (one swap on a verdict, read every refresh), so a peer that missed a broadcast learns within one refresh, not at `run_down` (7.5 min). The broadcast is its own advisory, expiring action (`leave` rejects a sender other than the leaver, and its mark is permanent). Re-admit: a new ephemeral id, or a heartbeat from the node. The digest-writer election honours the dead set.
6. **Every lifetime-derived constant restated** for heartbeat mode with a value and a test: `run_down`, the digest cadence, the prune horizon, `drain_settle`, the skew margin, and `EarlyRevoke`'s renewed-recently test (use the stamper's lifetime, or a heartbeat last-heard).
7. **Fresh fields.** Held, cap, drain, ramp, roles and `search_since` ride the heartbeat or the announce; a test of their visibility latency.
8. **Mixed and rolling fleets.** A cluster-scope gate (a cluster setting every node reads, not a node-start flag) plus a rule that a node with no heartbeat handler (Java, or off) is alive-by-lease, never suspect, and outside the ring; a rollout order (verdicts on everywhere, then the anchor); a rollback procedure.
9. **Costs measured.** Heartbeat messages, bytes, CPU and the tracker's memory next to S3 requests, provisional; the CPU figure is measured, not stated.

### Stage 1 as built, and measured (emulator and real nodes, provisional)

- The accepted age is the refresh period (20 s at the shipped timing), not half of it: with half, a third of the ticks still read the store; with the period, about 15%. The setting stays off until a fleet run.
- A node asks at most two peers, then reads the store. The digest writer always reads the store, so **its reads stay `3 × (N + 2)` a minute**: stage 1 removes the others' reads, not the writer's. At 10,000 nodes in clusters of 400 that cuts about 1,000 of the 1,500 GET/s and leaves about 500 GET/s of writer reads. Removing those needs the digest to be written from what the writer is told, which belongs with stage 2.
- Idle hour, 20 nodes (rows `lease.peer_view.idle.*`): with every node ticking at one instant the others make 876 GETs together (-87% against about 6,800 without the setting), a best case; **with the nodes ticking one second apart, as real ones spread over a period do, 2,697 (-60%)**, which is the figure to plan on. The writer's 3,960 are unchanged; 0 LIST; renewal PUTs unchanged.
- Real nodes over the real transport (`boot_peer_view.rs`, three runs): two nodes made 88, 94 and 91 GETs in 6 s without the setting and 30, 28 and 43 with it (-63%, at a 300 ms refresh period).
- What the review of the first build changed (two independent reviewers agreed): an adopted view always carries this node's own lease and never reports it as having left; a lease that expired or was revoked while naming write-log epochs is a dead member (`dead_with_epochs`), not a missing one; a view not newer than the one held is refused; a clock that goes back withholds the exported view; repeated or malformed ids are dropped; the exported snapshot has a lock of its own so a peer is not kept waiting on a refresh; a pull's deadline is an eighth of the renewal period (at most 500 ms) because it runs on the thread that renews. Not done: nodes that adopt a view do not prune long-dead leases (the digest writer, which always reads the store, does), and every node answers the view action whether or not its own setting is on.
- Cost on the other side: one 500 ms-bounded transport call a refresh period a node whose pull succeeds, the answer about 300 bytes a member (about 120 KB at 400 members), zone-local first. No extra CPU was profiled; the encode is one pass over an already shared snapshot.

## Alternatives considered

- **A longer lease lifetime only** (`serverless.lease.ttl_millis`, already a setting): a 5 min lifetime cuts renewal PUTs by 80% and the refresh by the same ratio with no new mechanism, at the cost of a lost host staying owner of its shards for up to the lifetime. It is the operator's lever today and stays one.
- **Stage 1 alone**: removes the `O(N)` reads and about 80% of the GETs with no liveness risk. It is built first because it carries none.

## Consequences

- Stage 1 turns about 1,500 GET/s of membership reads at 10,000 nodes into a small `O(clusters)` rate plus intra-zone transport, at no change to a takeover or to the lease formats.
- Stage 2 is the only way to cut the 500 PUT/s, and it trades a stated detection and propagation design for it. Until its conditions hold in a spec the lease cadence is untouched, and shipping it default-on additionally needs the measurements of the switch rule.
- A mixed fleet keeps stage 1's behaviour and loses only the saving; stage 2 is Rust-only by gate.

## Review record

Reviewer 1 and reviewer 2 (independent subagents, briefed with the ADR, the principles and the code, not with a conclusion) both returned **accept with changes**. They agreed on: wrong or inconsistent cost figures (fixed above: 6 GET non-writer, 9 averaged, 1,500 GET/s); a takeover latency claim that ignored the shard head's own claim; the loss of the holder's self-fencing and of "a renewal in between wins" under long anchors; partition and correlated failure as revoke inputs; unreliable death propagation (7.5 min pull, `leave` unusable by a third party); every lifetime-derived constant needing a restated value; and the mixed or rolling fleet gate. Both recommended building peer-pulled state first and holding the liveness change behind a re-review. This text does exactly that.

### Default-on review (2026-12-03): stays off

Two independent reviews of flipping `serverless.lease.peer_view` on both rejected it, on the switch rule's evidence and not on a code defect. The only A/B is three nodes on a shared fs store (write p99 off 130, 113, 110 ms; on 110, 112, 111 ms), which is about as large as the 5% bar. Cross-zone bytes were not measured, and this ADR names zone-local-first as a condition. A view up to about two refresh periods old is a stated downside that no test bounds. So the setting stays off until a multi-zone or fleet run reports requests, bytes and view staleness together. Review notes to fix first: a pull on the lease thread can delay renewal when peers are slow (needs a slow-peer test), and the health route consults the view.

### Stale views refused, digest writer asked first (2026-12-17)

A pulled view may hold copies that run out before the taker's next refresh, which would show a live owner gone. Re-reading each such copy grew with nodes squared (zone-loss-takeover RESULTS Z35). Two independent reviews agreed on refusing such a view whole and reading the store instead, with the digest writer asked first when it is in the taker's zone, and asked for four changes, all made: a view read before a dead notice is refused, as is one that leaves out or shows dead a member held live; the horizon is at least half a lifetime; the writer is asked first only in its own zone, since cross-zone bytes grow with nodes squared. Simulated reads (RESULTS Z36) never exceed the store path's. The setting stays off until booted fleets measure transport bytes and a crash's window; details in [the peer-view spec](../specs/peer-view/SPEC.md).

### Default-on review (2026-12-18): stays off

Two independent reviews of flipping `serverless.lease.peer_view` on, with the zone-loss-takeover RESULTS Z36 booted runs (members reads 26% lower at 12 nodes and 46% at 20, idle and loaded; write p99 within 2% by fleet pair; search p99 run noise in both modes; transport +170 and +440 KB a minute, own zone), both answered stay off: the cost numbers meet the switch rule, but conditions of the 2026-12-03 review are still open. Before the next review: a test where a slow or black-holed peer is asked and the renewal still lands within its period; a decision on the health route, which reads the view (`health_route.rs`); view age at adoption and the digest writer's pull rate measured on a booted fleet; the zone-loss and takeover suites run once with the setting on.

### Default-on review (2026-12-18, later): on

Two independent reviews, briefed with the evidence and the two earlier reviews' conditions, both answered flip on. Each earlier condition now has evidence: a booted fleet whose digest writer is stopped renews within a period and a tick (peer-view AC-22, a planted 30 s pull deadline turns it red); the health route's lag is decided and stated in the spec (advisory, at most one refresh period, never a live member shown gone); at 20 booted nodes views are taken at a mean age of 2.6 s and the digest writer serves 0.3 a second; every node test suite, the zone-loss, zone-verdict, frozen-process and takeover boot groups among them, passed with the setting on except the three tests that pinned the off default. The switch rule's numbers were already met (members reads 26% and 46% lower at 12 and 20 nodes, write p99 within 2%, search p99 run noise, reads never above the store path in simulation to 100 nodes). Noted for later, not blocking: booted runs stop at 20 nodes, transport volume grows with nodes squared (in zone), and turning it off takes a rolling restart. Before the switch could be removed, a booted run of 50 or more nodes measures transport bytes, the digest writer's egress and CPU.
