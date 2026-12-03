# Lease heartbeat: peer heartbeats carry liveness, the S3 lease is the anchor

## Serves

[ADR 0113](../../adr/0113-membership-state-moves-between-peers-first-heartbeats-and-a-lease-anchor-second.md) stage 2, sections 3 and 4. Builds on [peer view](../peer-view/SPEC.md) and [node leases](../node-leases/SPEC.md).

**Status:** two independent reviews (2026-12-03) both answered accept with changes; their changes are applied here (review record at the end). Code starts with the `verdict` slice, behind a default-off setting; the `anchor` value needs a measured fleet run before it is ever on.

## Problem

A node pays 3 renewal PUTs a minute, 60% of the membership PUT bill (about 500 PUT/s at 10,000 nodes). Peer view cannot touch them. Stretching the lease alone makes a live node read as expired to Java peers and to takers. Heartbeats let a node be judged dead in seconds while its S3 lease is rewritten rarely.

## Change

**Setting.** One enum cluster setting `serverless.lease.heartbeat`: `off` (default), `verdict`, `anchor`. Read from persisted cluster settings each poll. A node acts on the **lowest value it believes every live node reports**: it stamps the anchor only when every live lease it holds advertises both the handler and `verdict`-or-higher; a node that has not read the setting is `off`. Nodes may disagree for one poll period; the rule above makes disagreement fall back to `off` behaviour, never forward.

**Handler advertisement.** A lease advertises the handler as a role string `heartbeat` in its existing `roles` list (a free string list the Java reader keeps and ignores). No new field, and the lease format stays byte-identical. A fixture proves the Java decoder and the node-leases AC-1 round trip accept it.

**Anchor.** In `anchor` the lease is stamped `anchor_millis` (300,000) and renewed every `anchor / 3` (100 s): 0.6 PUT a node a minute, -80%. Shard heads keep stamping 60 s.

**Ring.** `internal:serverless/lease/heartbeat`, signed like the other lease actions. Each node is watched by `k = 3` watchers by rendezvous hash over the live nodes advertising the handler, one in another zone when one exists. A node's ring is built from its own (possibly stale) view, so watcher sets may differ between nodes; this is tolerated because a verdict needs the nodes' own answers, not agreement on the ring (see Verdict). Watchers ping every 5 s over pooled connections on a path the bulk and search pools cannot starve, and the watched node **acks** each ping; the ack carries the fresh fields.

**Verdict.** A watcher suspects after `suspect_after` = 15 s without an ack on its monotonic clock. The suspecting watcher (the *verdict holder*) then asks two other nodes of its own ring view that also suspect, or probes, and the indirect probe goes through 3 peers that are not its ring neighbours, with a 2 s timeout and no retry. The verdict is dead when at least 2 distinct watchers (itself included) report no ack and the 3 indirect probes get no answer from the node. A dead watcher counts as no vote. A verdict then does, in this order: (1) the existing `EarlyRevoke` swap of the lease through `LivenessOracle::revoke` (single flight per `node#ephemeral`, bounded cache); (2) removal from the members index (one swap); (3) the advisory `dead` broadcast, an expiring action of its own. A crash between steps leaves the revoked lease as the evidence, and any peer that reads it finishes steps 2 and 3. The reverse order is forbidden: an index entry removed with the lease still live leaves no evidence.

**The takeover floor.** A takeover still needs the shard head claim to lapse and then the revoke. Heartbeats only make the revoke possible before the anchor ends.

## Acceptance criteria

- AC-1: takeover bound. with a verdict, a lost host's shard is taken within claim 60 s + `suspect_after` 15 s + probe 2 s + one acquire, tested at 90 s on a simulated clock. **Without a verdict** (stand-down or rate cap) the bound is the anchor plus the claim, 360 s, and is tested. Zone loss is the stand-down case and is the stated cold-start event.
- AC-2: holder self-fencing. a node's ownership validity is bounded by the last **ack to a ping it received** plus `self_fence_after` = 15 s (three ping periods, so two lost pings or a 10 s pause do not fence it) on its monotonic clock. Past it the node stops acting as holder, re-reads its lease, and either resumes after an ack or re-enrols under a new ephemeral id. Tests: a one-way partition (pings arrive, acks lost), a paused node, and 1% loss with no spurious fence over a simulated day.
- AC-3: verdict protocol. the two-watcher, three-probe rule above, with the node answering only indirect probes never declared dead, a dead watcher counted as no vote, and divergent ring views (each node holding a different view) reaching the same verdict for a truly dead node. The multi-watcher dead verdict is the stated exception to "a timeout never revokes", because the anchor is too long to wait out.
- AC-4: partition and correlated failure. an observer stands down when more than 30% of a random sample of 20 non-ring peers fail to answer it. The threshold sits below a one-third zone loss on purpose: that case waits for the anchor (AC-1). A rack-sized loss under 30% still reaches a verdict through the sample. Cluster bound: at most `max(2, N/50)` revoke swaps a minute **in total**, enforced by the members index CAS (an observer that loses the swap re-reads and stops; retries per verdict capped at 3), tested with 100 simulated observers. Tests: 60/40 and 90/10 partitions revoke nobody from the minority's view and the majority revokes the minority's nodes only through the cap, a paused observer resumes without a verdict, and the self-isolation guard keys on the random sample plus one store read.
- AC-5: death propagation. the verdict removes the id from the members index so a peer that missed the broadcast learns on its next refresh. Re-admission: a new ephemeral id, or an ack from the node. A node that sees a `dead` advisory naming it, or finds its own lease revoked, re-enrols at once, not at its next renewal (up to 100 s). The digest writer election skips the dead set. Tests: a dropped broadcast is learned within one refresh period, and a falsely revoked live node flaps back within one ping period.
- AC-6: constants. in `anchor`, `run_down` is 150 s; the digest cadence and its staleness window stay the 60 s liveness figures (`lifetime / 3` = 20 s) because the digest is built from verdicts and the index, not lease expiry; the prune horizon is 10 anchors; `drain_settle` and the skew margin stay the 60 s values; `EarlyRevoke`'s renewed-recently test uses the stamped lifetime of that lease. Java peers and Java takers read a dead Rust node as alive for up to the anchor, 300 s: that cost is stated, and `anchor` stays off while the cluster contains a Java node that is a taker.
- AC-7: rollback. setting the gate to a lower value makes every node re-stamp a 60 s lease at once on the next poll (not at the next renewal), and the dead-node-during-rollback case is tested: a node that dies between the setting change and the re-stamp is still revoked by a verdict, because `verdict` stays until all leases are short again.
- AC-8: mixed fleet. a node with no handler (Java, or off) is alive-by-lease, never suspect, never in the ring, never a watcher. A Java node that joins after the anchor is stamped sends every Rust node back to 60 s stamping at the next poll, as in AC-7, tested.
- AC-9: fresh fields. held, cap, drain, ramp, roles and `search_since` ride the ack, and their visibility latency is at most one ping period in a test.
- AC-10: rollout. two separate settings values, `verdict` then `anchor`; `anchor` is refused while any live lease lacks the handler role, evaluated on the node's own view and re-evaluated every poll.
- AC-11: cost measured, provisional. per node, heartbeat messages a minute, bytes, **cross-zone bytes per node per hour** (limit: under 10 MB at 400 nodes, k = 3, about a third of pings crossing zones), CPU of the ping path and the tracker's memory, next to S3 requests. Baseline for the 1% bound: the S3 requests and process CPU of an idle node with `off`, measured the same way; the setting must cost under 1% of that node's CPU and its heartbeat plus verdict requests under 1% of the cluster's total requests.
- AC-12: bounded memory. the watcher table and indirect-probe cache are bounded by `k * max_members`, with `// ALLOC:` bounds and no unbounded channel.
- AC-13: crash order. `revoke_dead` crashes tested between steps 1 and 2 and between 2 and 3 (`crates/cluster/tests/leases/heartbeat_crash.rs`): a peer finishes the verdict from the revoked lease alone.

## Test plan

A simulated clock and network fault injector in `oss-cluster` (partitions, pauses, one-way loss, drops), then real nodes in `oss-node` for AC-8 and AC-9. Each test is written first against the missing API. A planted violation in `scripts/selftest-checks.py` for any new gate.

## S3 request budget

Rows in [request-budgets](../../request-budgets.md): `lease.heartbeat.idle.renewal_puts_per_hour` (exact, 12 a node in `anchor`, 60 in `off` and `verdict`), a row that a heartbeat makes 0 S3 requests, and the verdict path: one lease swap, one index swap, at most 3 retries, and a 100-observer storm bounded by the cluster cap. A test fails if a PUT is added. Heartbeat transport is reported as messages and bytes (AC-11). Mixed-fleet fallback count is asserted (AC-8).

## Review record

Two independent reviews, briefed with this document and the ADR, not the author's view, both **accept with changes**. They agreed on: the takeover bound fails when the stand-down withholds verdicts (AC-1, AC-4), the self-fence input and verdict protocol were underspecified (AC-2, AC-3), the one-bool versus two-value gate was inconsistent (Setting), the handler advertisement needed a named field (Handler advertisement), rollback is anchor-long not one renewal (AC-7), and the cross-zone byte and budget limits were missing (AC-11, budget). One reviewer added the write order (AC-13) and the revoked-node flap (AC-5); the other the mixed-fleet saving (AC-8, AC-6). Answers to the open questions: keep the 90 s floor, add no lease read before a revoke, and fix the ping and suspicion pair from the AC-11 measurements.

## Build record

The verdict slice (probe action, judge, per-observer cap) was reviewed by two independent code reviewers. Open items they found that stay open, so `verdict` stays off until they land (the cap item below has landed and is kept for the record):

- The cap of `max(2, N/50)` a minute is now counted across the cluster in its own register, `cluster/members/members-verdicts` (the times of the last minute's verdicts, taken by compare-and-swap, 1 GET and 1 PUT a verdict, budget row `lease.heartbeat.verdict.slot_requests`). It is a register of its own and not a field of the members index, so no existing record changes. An observer also keeps its own count first, which costs no request.
- The stand-down sample is the deterministic top 20 by rendezvous rank, not a random sample.
- A revoke whose index step fails leaves the lease revoked and the index entry; nothing in the judge retries it (AC-13's peer finish covers the crash case only).
- A co-watcher's `silent` answer is one fresh ping of its own, not 15 s without an ack; the three probes outside the ring carry the protection.
- The cluster register, from two more independent reviews: the watchers of one dead node share one slot (a line is the verdict time and `node#ephemeral`); a slot taken for a verdict that then finds the node renewed, or loses the revoke swap, is kept for the minute, which errs toward fewer revokes; a time more than a minute from an observer's clock is ignored, so a fast clock cannot hold slots; a register that cannot be decoded blocks verdicts (fail closed) until an operator deletes it; each observer computes its own cap from its own view of the fleet, so views that differ widely admit slightly different counts. Someone should confirm the Java shell never lists `cluster/members/`.
