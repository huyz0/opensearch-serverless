# A scheduler visits the registry shards that hold a tenant

## Serves

Invariant I-1 and the cost rule that requests scale with nodes and bytes. Measured on three nodes over RustFS (provisional): one alerting monitor made every node read all 256 registry shards a minute, 248 GET a node a minute, against 1 GET a minute with no monitor. At 500 nodes that is about 128,000 GET a minute for a registry that names one tenant.

## Change

- A schedule registry may keep a bitmap register (`<namespace>/registry/active`, 256 bits) naming the shards that ever held a tenant. A registration sets its shard's bit **before** it names the tenant, by compare-and-swap, and only the first time this process sees the bit clear (one read, one swap, once for each shard a process registers into; the bitmap changes at most 256 times in a deployment's life, so it is never contended in steady state). Removal leaves the bit: a stale bit costs one empty shard read.
- `visit_shards` answers with the shards whose bit is set: one read. A registry with no bitmap builds it from one scan of the 256 shards, once ever, and creates it. Every 12th visit a node scans all shards and adds any bit that is missing, so a tenant registered by a build that does not set bits is seen within 12 refreshes.
- The alerting scheduler visits those shards instead of all 256.
- The schedulers' refresh default is 300 s, as the alerting and AD specs state (`OSS_SCHEDULER_REFRESH_MS`, was a fixed 60 s), a 5x cut for everything else a refresh reads (each tenant's monitor index).
- Switch: `OSS_REGISTRY_ACTIVE_SHARDS`, default on. The behaviour with it off is the old scan of 256, and the old tests pin it.

AD and ISM do not scan the 256 shards: both read one marker of their own set.

## Acceptance criteria

- AC-1: a registry without the bitmap visits all 256 shards.
- AC-2: with it, a visit of an empty registry is one request, once the bitmap exists.
- AC-3: with two tenants registered, a visit is one request and names exactly their shards.
- AC-4: a tenant registered without a bit is found by the repair scan, on the 12th visit.

## S3 request budget

`alerting.visit_empty.requests` and `alerting.visit_two_tenants.requests`: 1 each, where a refresh was 256. A node's standing alerting cost with a few tenants falls from 256 reads a minute to about 2 reads every 5 minutes, plus 256 reads an hour for the repair scan.

## Risks

A build that does not set bits registering while the bitmap exists is found only by the repair scan (up to 12 refreshes, 1 hour at 300 s). A registry whose shards are all in use (about a million tenants) reads all 256 each refresh, as before, but at a fifth of the rate.
