# Collecting node packs on Rust stock members

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md). A Rust stock member hosting `hybrid` writes its shards' bytes into node packs ([ADR 0024](../../adr/0024-node-packs-in-the-writer.md)). The commit register under a shard's prefix only names those bytes. Serverless nodes run the pack collector ([ADR 0025](../../adr/0025-node-pack-collection.md)) from their boot, but stock members do not boot that way, so nothing deleted a member's packs. That covered packs left by merges, by copies dropped on a delete, and by indices the [stock delete reclaim](../stock-index-delete/SPEC.md) had purged.

## Decision

The options brief is `/mnt/project-files/stock-mode/m3-stock-pack-collect-options.md` in the project files. Two independent reviews agreed on option A: start the same collector thread on every member with a bucket, elected over the bucket leases, under these conditions.

- **References come from the commit registers alone.** A member's index descriptors are its own in-memory projection of the applied state, which can lag behind it or leave an index out (a failed settings record). In serverless, a missing descriptor means the index holds nothing. Here, a member's pass reads each shard's commit register straight from its key, which names the incarnation (`CommitReferences::by_shard_registers`). Members never use buckets.
- **A pass starts only while the member follows the manager** (its fence holds) and after it has applied a state. A pass under way when the fence drops finishes: what it deletes depends only on the registers in the bucket and holds read for each pack. A member that stopped following keeps a frozen view of the leases and could still elect itself.
- **A stock snapshot in progress holds the packs of its indices.** The export reads files where the commit recorded them, node packs included, and a merge during the export could leave a pack it is reading unnamed.
- **A copy whose writer is elsewhere reads its commit at least every 30 seconds**, whatever `index.refresh_interval` says, `-1` included. A pack is deleted only after two passes at least 60 seconds apart find no commit naming it, so a copy that read its commit within 30 seconds before a search still has that commit's bytes. A copy kept on an older commit, as stock keeps one at `-1`, could otherwise fail its searches once a merge left its packs unnamed. On these members the primary already sees each commit as it is published, so a replica showing a newer commit is no further from stock than the primary.
- **No new setting.** The existing node setting `serverless.segments.node_pack.collect` (on by default) governs collection, as on serverless nodes.

## Acceptance criteria

- AC-1: a stock member's pass reads a shard's commit register with no descriptor. A register names its pack whatever the member's projection holds, and a removed register names nothing.
- AC-2: a member whose gate is shut (its fence does not hold, or it has applied no state) runs no pass and sends no request.
- AC-3: a pack that nothing names is kept while a stock snapshot or clone in progress covers its index, and deleted otherwise.
- AC-4: in the stock rig, the node packs of a hybrid index deleted through Java are collected after its commit registers are reclaimed and the members restart, and the packs of an index kept beside it stay, with its documents counted.
- AC-5: a copy whose writer is elsewhere reads its commit at least every 30 seconds, at any `index.refresh_interval`, and 30 seconds is at most half the collector's sighting gap.

## Costs

These are the serverless collector's costs, and they scale with nodes, not indices. A member that is not elected sends nothing. The elected member sends 16 index-register GETs a ten-minute window, plus a ledger GET for each node the index registers list: about 2,300 + 144 × members GETs a day per cluster. With live packs it also sends a sidecar GET per node per pass, and a HEAD plus header and register reads for each pack that falls due. A LIST of points in time is sent only when a pack is due. The first pass of a cluster seeds once with a LIST of `packs/`.

## Not in this slice

- The election uses the bucket leases, as on serverless nodes, not the stock cluster state. Two members briefly electing themselves is safe, because each reads the registers in the bucket.
- Packs of members that left the cluster are retired as on serverless nodes, once their leases lapse.
- The snapshot hold is read from the collecting member's own applied state. A member lagging the primary's member by more than the sighting gap while its fence still holds could miss a snapshot that started meanwhile; Java removes a member lagging past `cluster.follower_lag.timeout` (90 s by default), and the export must also have read a commit whose packs a merge then left unnamed in that window.
- A pack is judged by the commit registers alone, which is right only because members never put an index in a compact bucket (the projection's descriptors carry no bucket, and the member refuses bucket configuration). A member that ever does must read the bucket manifest too.
- As on serverless nodes, a live member's newest block of eight reserved ordinals is never judged, since an ordinal there may be reserved and not yet written. A member that wrote few packs since it started keeps them until it writes more or restarts.
- A member's pass also lists points in time when a pack is due; stock members serve none, so that list is empty.
