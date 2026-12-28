# A lease renewal that did not land is tried again at the next tick

## Serves

The goal that a live node keeps its lease through a short store outage (see [node-lease-refresh](../node-lease-refresh/SPEC.md) and [host-loss-writes](../host-loss-writes/SPEC.md)). Ported from the EBS branch (75acd499, c7d8582d), where two reviews and a tie-break decided it.

## Change

The lease thread started a new period at every attempt, so a renewal the store failed was tried again a whole period (20 s) later. At a 60 s lease two failures in a row (at +20 s and +40 s) left the next try at +60 s, after the lease had run out, so peers took a live node's shards over.

- `Membership::renew` notes `renewal_failing` when its lease did not land (the expiry it stamped did not move) and the cause can clear on a retry: `Contended`, or the store `Throttled`, `Unavailable`, `Conflict` or `Busy` (not a stream error: that is the lease's own buffer bound and fails again). Never for a duplicate id, a lease that does not fit, a revoked lease (which already asks for its renewal), or a lease that landed before its enrolment failed. A landed renewal clears it.
- The lease thread (`boot::renew::due`) then calls `Cadence::retry_due`: due once a tick or a quarter of the period (the longer) has passed since the last attempt. A retry, like a renewal asked for (a revoked lease's, or the heartbeat role's first), is one more renewal in its period and leaves the period's phase alone (`Cadence` keeps `renewed`, the periodic phase, apart from `tried`, the last attempt). Until 2026-12-16 every attempt restarted the period; that moved a node's renewals off its refreshes for good, so the digest writer carried copies most of a period old and readers re-read about 60% more lease registers (measured on the EBS branch, 419d28e9, four loaded twelve-process fleets).

Not changed: the lease lifetime, the renewal and refresh periods, a node whose renewals land and are never asked for. The phase is kept to within a tick (the period counts from the tick that found it due, as the refresh period does).

## Acceptance criteria

- AC-1: a renewal that did not land for a cause a retry can clear is noted failing until one lands; a duplicate id or a lease that landed before its enrolment failed is not.
- AC-2: the lease thread tries a failing renewal again at its next tick, no oftener than a quarter of the period, spaced from the last attempt of any kind; a retry or a renewal asked for keeps the period's phase: the next renewal due by the period comes when it would have without it.

## Test plan

- AC-1: `crates/cluster/tests/it/leases/nudge.rs`.
- AC-2: `crates/node/src/boot/renew_retry_tests.rs`, and `a_renewal_not_failing_is_due_once_a_period_even_when_it_failed` and `an_asked_renewal_is_due_now_and_keeps_the_period` in `crates/node/src/boot/renew.rs`.

## S3 request budget

A node whose renewals land and are never asked for makes no extra request (budget rows `lease.renewal.requests` and `lease.idle.writer_swaps_per_hour` hold). A renewal asked for (a revoke, the heartbeat role's first) or a retry that lands is one renewal PUT more in its period, where it used to replace the period's; both are rare and bounded per event. A failing node makes at most four renewal calls a period while the store fails (at a 60 s lease every 5 s tick, about 8 attempts before the lease runs out, so a store outage up to about 35 s keeps the lease; under a 300 s stamp every 25 s), which scales with nodes only.

## Switch

None: no extra request while renewals land, so the switch rule asks for none (the branch's tie-break).

## Risks

- Under a store-wide SlowDown, up to four times the lease renewal rate on `cluster/members/` while it lasts, with no time limit (each call may cost the client's own retries, and a call on the conflict path about four requests). The branch's reviews took that over losing leases, since lease writes are a small share of a node's requests. It stops as soon as a renewal lands.
- **A renewal whose answer was lost** (it applied, the answer did not arrive) leaves the node's generation stale: the next attempt conflicts, reads, swaps again, and marks the lease as revoked underneath, so the node lets go of every shard it held while alive. This is not new (the next period's renewal did the same); the retry makes it happen about 5 s after the failure instead of 20 s. Follow-up: a node that finds its own just-written lease in the register is not revoked.
- With the slow-start ramp on, each retry counts as a renewal step, so the ramp steps faster while renewals fail. Once the lease has lapsed, the fence thread and its warning run at each retry. No store request either way.
- Whether the lease landed is read from the expiry it stamped moving, so a renewal that lands with the very same expiry (same millisecond, or a clock stepped back) and then fails its enrolment is retried once early.
