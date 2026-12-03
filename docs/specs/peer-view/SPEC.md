# Peer view: the fleet view pulled from a peer

## Serves

[ADR 0113](../../adr/0113-membership-state-moves-between-peers-first-heartbeats-and-a-lease-anchor-second.md) stage 1. Builds on [node leases](../node-leases/SPEC.md). Stage 2 (heartbeats, the lease as an anchor) is not built here and needs its own reviewed spec.

## Change

- `oss-cluster` gains `Membership::export_view` (the live and dead leases the node holds, the members index generation, and the age of the **store** read they derive from), `Membership::refresh_from_peer(source, max_age)` and the `ViewSource` trait. A pulled view is taken when its age is within `max_age`, its index generation is not older than the one held, and its lists are within `max_members`; expired and revoked leases in it are dropped. Otherwise the node refreshes from the store as today. The digest writer (the live member with the lowest id, when its digest is due) always refreshes from the store. At most `PULL_ATTEMPTS` (2) peers are asked.
- `oss-transport` gains the action `internal:serverless/lease/view`: no request body; the answer carries the age, the generation and the two lease lists as their own bytes, each list bounded by `MAX_VIEW_LEASES`.
- `oss-node` answers it (`ViewHandler`) and pulls it (`TransportViewSource`): a random live peer of the node's own zone first, else any, never itself or a revoked one, a 500 ms deadline, signed like the other lease actions. A Java node has no handler; that is no answer and costs a store read.
- Setting `serverless.lease.peer_view` (`OSS_LEASE_PEER_VIEW`), default on, read when a node starts; off is today's store-only refresh, which the existing tests pin. With it on the lease thread calls `refresh_from_peer` with `max_age` equal to the refresh period (a third of the lifetime).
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
- AC-11: the setting is on unless set off, off gives the store-only refresh, and a value that is not a boolean refuses boot.

## Test plan

`crates/cluster/tests/leases/peer_view.rs` (AC-1 to 7) over the emulator on a simulated clock; `crates/transport/src/actions/lease.rs` (AC-8); `crates/node/src/lease_view.rs` (AC-9); `crates/node/tests/server/boot_peer_view.rs` (AC-10); `boot/config/tests/switches.rs` (AC-11). Each was written first against the missing API.

## S3 request budget

Rows `lease.peer_view.idle.writer_gets_per_hour`, `others_gets_per_hour` and `lists_per_hour` in [request-budgets](../../request-budgets.md). Renewal PUTs are unchanged. Transport cost: one call a refresh period a node, the answer about 300 bytes a member; a zone-local peer is asked first because cross-zone transfer is billed.

## Switch

`serverless.lease.peer_view`, default on after the switch rule's measurements: no extra store request (the rows), no write-latency change in a three-node A/B at a 900 ms lifetime (p99 130, 113, 110 ms off and 110, 112, 111 ms on; p50 104 to 105 ms both; emulator-class, provisional), and the 952 node integration tests pass with it on. The one downside is a view up to about two refresh periods old, which nothing that decides ownership reads. A fleet run is still owed. Off keeps the store-only refresh and `boot_peer_view` covers both.

## Risks

- A pulled view is up to one refresh period older than a store read, so a view can be up to about two periods old where it was one. Nothing that decides ownership reads it; a join is announced; a death shows at expiry, a lifetime away.
- Views pass between peers but their age never resets, so no loop of stale views can outlive the bound.
