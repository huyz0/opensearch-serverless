# Peer view: the fleet view pulled from a peer

## Serves

[ADR 0113](../../adr/0113-membership-state-moves-between-peers-first-heartbeats-and-a-lease-anchor-second.md) stage 1. Builds on [node leases](../node-leases/SPEC.md). Stage 2 (heartbeats, the lease as an anchor) is not built here and needs its own reviewed spec.

## Change

- `oss-cluster` gains `Membership::export_view` (the live and dead leases the node holds, the members index generation, and the age of the **store** read they derive from), `Membership::refresh_from_peer(source, max_age)` and the `ViewSource` trait. A pulled view is taken when its age is within `max_age`, its index generation is not older than the one held, and its lists are within `max_members`; expired and revoked leases in it are dropped. Otherwise the node refreshes from the store as today. The digest writer (the live member with the lowest id, when its digest is due) always refreshes from the store. At most `PULL_ATTEMPTS` (2) peers are asked.
- `oss-transport` gains the action `internal:serverless/lease/view`: no request body; the answer carries the age, the generation and the two lease lists as their own bytes, each list bounded by `MAX_VIEW_LEASES`.
- `oss-node` answers it (`ViewHandler`) and pulls it (`TransportViewSource`): a random live peer of the node's own zone first, else any, never itself or a revoked one, a 500 ms deadline, signed like the other lease actions. A Java node has no handler; that is no answer and costs a store read.
- The pull is sent compressed, so the answer comes back deflated (the transport's Java-compatible deflate, level 3; an answer mirrors its request's compression): a fifth to a sixth of the view's bytes. No new action or switch: the message is unchanged, a peer of any version answers it, and inflating is bounded by the frame limit. The handler writes every lease through one scratch buffer an answer.
- Setting `serverless.lease.peer_view` (`OSS_LEASE_PEER_VIEW`), default on since 2026-12-18 (off until then), read when a node starts. With it on the lease thread calls `refresh_from_peer` with `max_age` equal to the refresh period (a third of the lifetime).
- A view is refused whole, and the store read, when it would leave a live member looking gone at this node's next refresh (Z36 of [zone-loss-takeover](../zone-loss-takeover/RESULTS.md)): a copy in it runs out within `next_refresh_millis` (the refresh period and the lease thread's longest tick) plus the skew margin, or within half a lifetime, which a store refresh would re-read; a copy live when the peer read it has run out since; it leaves out, or shows dead, a member of which this node holds a copy lasting that long; or it was read before this node last dropped a held copy for a dead notice (`forget_held_copy`). Of a live member the later of the pulled and the held copy is kept. Re-reading each short copy instead grows with nodes squared (Z35) and was dropped.
- The first of the two pulls goes to the digest writer (`Membership::digest_writer`, the first member by id whose copy is live), whose copies are the freshest, when it is in this node's zone; otherwise, and on the second pull, a random peer as before.
- Not changed: the lease, its renewal and cadence, the digest and who writes it, `revoke`, `is_live`, every `lease.*` row, the formats, any liveness rule. A pulled view is advisory exactly as the refreshed view is.

## Acceptance criteria

- AC-1: a view no older than the bound is taken and the refresh makes 0 requests.
- AC-2: a view older than the bound is not taken and the node reads the store.
- AC-3: the digest writer reads the store even when a young view is offered.
- AC-4: a taken view keeps the age of its store read: the age it exports grows from that read, not from the pull.
- AC-5: a view whose index generation is older than the one held is refused.
- AC-6: expired and revoked leases in a pulled view are dropped; a list longer than `max_members` refuses the view.
- AC-7: an idle hour of 20 nodes at the shipped timing with the setting on makes the store requests of the rows `lease.peer_view.idle.*`: the writer's reads unchanged, the others' far below the 6,800 of the same hour without it (a best case, every node ticking at one instant), 0 LIST.
- AC-8: the answer round-trips on the wire; a truncated or empty one and a list past the bound are refused.
- AC-9: a peer of the node's own zone is chosen first, else any, never itself or a revoked one; the handler answers the view it holds and refuses before it has one.
- AC-10: started as real nodes over the real transport, two nodes with the setting on make fewer store GETs in a window than the same two without it.
- AC-12: an adopted view carries this node's own lease and does not report it as having left.
- AC-13: a lease that expired or was revoked while naming write-log epochs is in `dead_with_epochs`, one that names none is dropped, and neither is live.
- AC-14: a view whose store read is older than the one held is refused; a clock that went back withholds the exported view until a store read replaces it.
- AC-15: repeated and malformed node ids in a pulled view are dropped.
- AC-16: with nodes ticking spread over the refresh period the others' reads stay at the row `lease.peer_view.idle.spread_others_gets_per_hour`.
- AC-17: a view with a copy that runs out before the next refresh and the skew margin, or within half a lifetime, is refused and the store read; one whose copies outlast both is taken with no request.
- AC-18: a view holding a copy that was live when the peer read it and has run out since, or leaving out a member this node holds a lasting copy of, is refused and the store read.
- AC-19: a view read before this node dropped a held copy for a dead notice, or showing dead a member this node holds a lasting live copy of, is refused.
- AC-20: in the idle hours of 20 nodes every view taken keeps every node live.
- AC-21: the first pull asks the digest writer when it is another live node of this node's zone (one zone when none are named), never itself, a revoked node or one of another zone.
- AC-22: in a booted fleet whose digest writer is stopped (it accepts connections and answers nothing), every other node's renewals land at most a period and a tick apart, and a node of its zone counts its unanswered pulls.
- AC-23: each node counts the views it took, refused and had no answer for, the summed age of the views taken, and the views it served, shown in `serverless_cost.peer_view`.
- AC-24: a view pulled over a real socket crosses it in under a third of its bytes and reads back whole.
- AC-11: the setting is on unless set off (off until 2026-12-18), and a value that is not a boolean refuses boot.

## Test plan

`crates/cluster/tests/it/leases/peer_view.rs` (AC-1 to 7) over the emulator on a simulated clock; `crates/transport/src/actions/lease.rs` (AC-8); `crates/node/src/lease_view.rs` (AC-9); `crates/node/tests/server/boot_peer_view.rs` (AC-10); `boot/config/tests/switches.rs` (AC-11). Each was written first against the missing API.

## S3 request budget

Rows `lease.peer_view.idle.writer_gets_per_hour`, `others_gets_per_hour` and `lists_per_hour` in [request-budgets](../../request-budgets.md). Renewal PUTs are unchanged. Transport cost: up to two calls a refresh period a node, the answer about 275 bytes a member before deflating and about 43 after (`measure_answering_and_deflating_views`, release, provisional: 100 members 27.4 KB to 4.2 KB, 400 members 110 KB to 17.3 KB, 4,096 members 1.15 MB to 178 KB; answering plus deflating 0.43 ms, 1.95 ms and 23 ms a pull); the digest writer, then a random peer, both of the own zone when there is one, because cross-zone transfer is billed. The digest writer answers about N/20 pulls a second, N the nodes of its zone, (about 2 a second at 100 nodes in 3 zones). Simulated reads an hour (`phase.rs::measure_peer_views_asking_the_digest_writer_first`, provisional): 20 nodes 11,570 from the store against 4,796; 100 nodes 56,970 against 21,676.

## Switch

`serverless.lease.peer_view`, default **on** since 2026-12-18 (third default-on review, ADR 0113): the switch rule's measurements in zone-loss-takeover RESULTS Z36. Off stays a setting, read when a node starts (a rolling restart turns it off), and the off path stays tested: `boot_peer_view` and the proc rigs set it off explicitly. Before the switch could go: a booted run of 50 or more nodes measuring transport bytes, the digest writer's egress and CPU.

## Risks

- A pulled view is up to one refresh period older than a store read, so a view can be up to about two periods old where it was one. Nothing that decides ownership reads it; a join is announced; a death shows at expiry, a lifetime away.
- The health route (`_cluster/health`: node count, ebs lease flags) and `_cat/nodes` read the view the node holds. With the setting on they may show a join, a clean leave or a revocation up to one refresh period (20 s) later than without it; a live member never shows gone (AC-17 to AC-19). Decided (2026-12-18): accepted as stated, not changed: both are advisory and nothing that decides ownership, takeover or a write's quorum reads them.
- The pull runs on the lease thread before the next tick: two pulls of at most an eighth of the renewal period each (500 ms at most). A peer that accepts and never answers delays that node's ticks by up to a second; its renewals still land within a period and a tick (AC-22).
- One node that crashes makes every taker refuse every view while its last copy runs down (about 30 to 40 s): the fleet reads the store as it would without the setting for that window.
- The digest writer answers more pulls than other nodes; a slow or gone writer costs one 500 ms deadline before the second pull. At 400 nodes in 3 zones it answers about 7 pulls a second, about 14 ms of a core each second (1.4%, from the release timing above, provisional).
- Inflating an answer reserves from the asker's transport pool up to the frame limit while it runs (`channel.rs`), as every compressed answer does; a pull refused busy for it costs a store read.
- Deflating divides the bytes, not their growth: the fleet's view traffic still grows with nodes squared, about 1,200·N² bytes a minute before deflating and a sixth of that after (400 nodes about 32 MB a minute across the fleet, extrapolated). Considered and deferred (two reviews, 2026-12-19): an answer sending only the leases whose bodies changed since the asker's copy, keyed by a hash of each lease the asker holds; a busy node's load counts change at every renewal, so it gains little under load over deflating, for a new action and its fallback. Rejected: capping the pulls the digest writer answers, which moves bytes and saves none. Past a few hundred nodes the next step is views that carry only the fields their readers use, or views split by zone.
- Views pass between peers but their age never resets, so no loop of stale views can outlive the bound.
