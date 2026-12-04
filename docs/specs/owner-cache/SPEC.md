# Write routing: the owner of a shard is computed once a membership view

## Serves

`ClusterRoutes::owner` (crates/node/src/cluster_owner.rs) runs on every shard of every bulk: it filters the lease view and hashes every live writer (`oss_cluster::placement::owner`, rendezvous). Measured here, release build, one thread: 7.96 µs at 100 members, 26.3 µs at 300, 79.1 µs at 1,000, about 80 ns a member (provisional, one machine). A node answering 10,000 shard lookups a second at 300 members spends about a quarter of a core on it. It makes no S3 request; this is CPU on the write path, and it grows with the fleet.

## Design

`ClusterRoutes` keeps a bounded map `index name -> shard -> Owner`, valid for one placement view and dropped when the view changes.

- A view is the `Arc<[NodeLease]>` that `Leases::current` returns, compared by `Arc::ptr_eq`; the cache holds that `Arc`, so the address cannot be reused while it is compared. A refresh publishes a new `Arc`, so the cache is dropped at every refresh, which is also when lease flags (`revoked`, roles) can change. While this node's own unexpired lease is not yet in the refreshed view, `Membership::current` builds a new `Arc` on every call, so every lookup misses and costs what it costs today; the cache fills once the own lease is observed.
- `Departed` takes processes out of placement for a time with no event at expiry. A lookup reads `Departed::marks()` (bumped by every `mark`), then `Departed::quiet()` (no unexpired entry), then the view, in that order. The cache is read and filled only when quiet, and its stamp is the `marks` read first, so a mark landing meanwhile makes the next lookup start again. A lookup made while a process is departed is computed as today and not stored.
- A refusal as not the owner (`NOT_OWNER_MARK`) clears the cache, so a re-resolve never reads the entry that misrouted.
- Structure: an `RwLock` holding the current snapshot, whose map is split over 16 `Mutex`es by hash of (index, shard), each held only for a lookup or an insert, never across the placement. At most 4,096 entries a lock, 65,536 in all; a full lock is emptied. Lookup is by `&str`, no allocation on a hit beyond the owner id the uncached call also allocates.
- `Departed::is` skips its lock and its two `String` allocations when nothing was ever marked (an atomic count), which cuts the per-member cost of the uncached path too.
- No format, request or setting change; no switch: the result equals today's and the downside is a miss after each refresh, which costs what every lookup costs today.

## Acceptance criteria

- AC-1: for a view with no departed process, the cached owner of every (index, shard) in a sweep equals `placement::owner` over the live writers, on the first and the second sweep.
- AC-2: a second lookup in the same view is not computed again; a new view, a new mark, a clear and another shard each compute.
- AC-3: a refreshed view that changes the owner (a node joins, one is revoked) is seen by the next lookup.
- AC-4: `Departed::mark` takes effect on the next lookup, for the marked incarnation only.
- AC-5: no lock holds more than its bound.
- AC-6: `Departed::quiet` is false for an unexpired entry and true for none or only expired ones; `marks` counts marks.
- AC-7: a refusal as not the owner clears the cache.

## Review record

Two independent reviews, briefed with the code and not a conclusion, both returned accept with changes, applied above: the own-lease window that defeats `ptr_eq` is stated; `marks` is read before `quiet` and the view; the cache is cleared on a not-owner refusal; the single mutex became a snapshot with sharded locks and a borrowed key; `Departed::is` no longer locks and allocates when empty. Not measured: the cost of a hit (estimated well under a microsecond) and the uncached path after the `Departed::is` change; both need a release run of the node, which is not part of this change.

## Risks

A bug here misroutes writes to a node that does not own the shard; the owner refuses with `not_owner` and the caller re-resolves, so a stale entry costs a retry, never a wrong write (fencing is by conditional create). The cache key does not include `self_id` because it is fixed per `ClusterRoutes`.
