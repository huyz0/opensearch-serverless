# Dead leases: a node that is not a reaper reads them less often

## Serves

[ADR 0015](../../adr/0015-cluster-crate-and-node-leases.md): a dead lease that names write-log epochs is never pruned, and every node reads it on every refresh. Proactive takeover ([ADR 0021](../../adr/0021-proactive-takeover-from-the-node-log.md)) ends that read once the reapers have taken and collected the log, but until then, and for good when no reaper can act (a dead Java-built node under `rust_reapers_only`, reapers without pool room, the switch off), N nodes each make one GET per dead lease per refresh. At 200 nodes refreshing every 20 s that is 36,000 GETs an hour for each such dead node (provisional arithmetic).

## Design

Each `Membership` keeps, for a dead lease that names epochs, the copy it read and the time it may be read again. On a refresh it reuses the copy and makes no request until that time, unless this node may be a reaper of that dead node.

- Next read time: `read_at + interval`, with `interval = clamp(dead_for / 2, 0, ttl)` less up to a quarter of itself, a deterministic share per (this node, dead node) so a fleet does not read in the same refresh. `dead_for` is how long past its expiry the lease was when read; an early-revoked lease (expiry in the future) has `dead_for` 0, so it is read every refresh. A newly dead node is read every refresh; the standing read falls to about one in three at the default ttl.
- Two phases. A refresh first reads every id that holds no dead copy, which gives the new live view; only then does it decide, for each id holding a dead copy, whether to read it. The decision is the installed policy over that new live view, so a reaper that moves up because another reaper died in the same refresh reads fresh in that refresh.
- The policy is `ProactiveTakeover::may_reap`: this node is among the first `reapers + 1` for the dead node under the `rust_reapers_only` filter or under no filter (the collector's set), so it covers `due` and `DeadLogPass` with a margin for the stagger.
- Always read: this node's own lease; a lease a provider named this refresh; a lease whose interval has run out.
- The held copy is dropped when the lease reads live, gone, naming no epochs, or the id leaves the index, and `adopt` of a peer view clears all held copies.
- Peer views: a snapshot made while a held copy is reused carries the oldest held copy's read time as its `read_at`, so a view never gets younger by being passed on.
- No format change, no new request kind, nothing shared between nodes.
- Switch: installing the policy turns it on (`Membership::set_dead_read_policy`); the node does so only when `dead_lease_backoff` is set, default false until the counts are measured. Off is today's behaviour exactly.

## Acceptance criteria

- AC-1: with no policy, a dead lease naming epochs is read on every refresh and request counts are identical to today (existing tests unchanged).
- AC-2: with the policy on and `may_reap` false, a dead lease naming epochs is read at most once per interval, and the meter shows the saved reads.
- AC-3: with `may_reap` true it is read every refresh.
- AC-4: a reaper that moves into the policy's set in the same refresh (another reaper died) reads fresh in that refresh.
- AC-5: a held copy is reused with its `dead_with_epochs` entry intact.
- AC-6: a lease that renews is seen live no later than the end of its interval and its held copy is dropped.
- AC-7: a lease read gone, naming no epochs, or unlisted drops its held copy at once.
- AC-8: a lease a provider named is read at once; this node's own lease is never served from a held copy.
- AC-9: the peer snapshot's `read_at` is the oldest reused copy's read time, and `adopt` clears held copies.
- AC-10: an early-revoked lease (expiry ahead) is read every refresh.
- AC-11: `may_reap` is true for ranks below `reapers + 1` under either filter and false otherwise.

## Review record

Two independent reviews, briefed with the code and not a conclusion, both returned accept with changes, applied above: the exemption became two-phase over the new live view (the old-view rule was unsound); the cap fell from 2 ttl to 1 ttl with per-pair jitter; peer snapshots carry the oldest read time; the exemption covers both reaper sets with one spare rank. The reviews also named a shared digest of dead leases (one reader, zero per-node GETs, no staleness beyond the digest's) as the stronger fix; it needs a change to a blob the Java side shares and a check that the Java decoder tolerates expired entries, so it is the follow-up, not this change. The peer view (`OSS_LEASE_PEER_VIEW`, ADR 0113) already cuts store reads when on; the arithmetic above assumes it off.

## Risks

A paused node that recovers is seen live up to `2 * ttl` later by non-reapers. Reapers read fresh, and an action on a lease that has since renewed is already safe: fencing is by conditional create. A held copy is older than a fresh one only in `node_log`, which a dead node does not change; only a successor's `forget_node_log` clears it, and reapers read that fresh.
