# Kept page cache

## Serves

[node-page-cache-disk](../node-page-cache-disk/SPEC.md): the disk tier is emptied at every start, so a node that comes back on the same disk (a Kubernetes Pod that reattaches its slot's persistent volume after a roll or a restart) refetches from the store every page it held. In S3 mode nodes stay cattle; the disk is only a cache, but a warm one saves the GETs and the first-search latency of a cold one.

## Change

`serverless.node.page_cache_keep` (node scope, read at start, default false; needs `serverless.node.page_cache_dir`). On, the node builds its page cache with lucene-rust's `PageCacheConfig::disk_keep`:

- At start the tier loads the index a clean stop saved, when it was saved under the same identity (store endpoint and bucket, or fs root; base; branch; key layout version `v1`), page size and slot sizes; otherwise it starts empty, as without the setting. The log says which (`page cache disk tier loaded` / `starts empty` with the reason).
- When the node has retired (its server stopped, its writer gave its shards back, its lease released), the process saves the tier, outside the retire's deadline; a retire that overruns saves nothing: slabs synced, index written atomically. Only pages whose key names the blob they were read from (`is_versioned_key`) are saved, never the inline files of an empty commit. A crash or kill saves nothing, so the next start is empty.
- Each loaded page is checked against its CRC-32 on its first read; a mismatch is a miss (`page_cache.disk_rejected_pages` in node stats), never other bytes. Keys hold the blob key, which holds the index UUID and the term, and blobs are written once, so a page under a key cannot legitimately change.
- The tier's directory is locked while the node runs.
- The tier holds only pages read from the store. A commit the node itself staged and searched before publishing it (`serverless.wal.node_log.commits.checkpoint_millis`) was never read from the store, so it is not kept, and the node fetches it after a restart.

The node id that places shards on the node is not part of this: a node that keeps its id (the operator names a slot's Pod after the slot) gets the same shards back, and its pages are the ones it reads; a node with a new id reads few of them.

## Acceptance criteria

- AC-1: the setting defaults to false, is refused without a page cache directory, and reaches the page cache with an identity that names the store, base and branch.
- AC-2: a node that retires with the setting on saves its tier, and a node started on the same directory with the setting on loads it and serves a search of the same shard from the tier with no store GET of the file's pages.
- AC-3: a node started with another identity (another bucket, base or branch) starts empty.
- AC-4: node stats report `disk_hits`, `disk_kept_pages` and `disk_rejected_pages`.

## S3 request budget

Fewer GETs after a restart; none added. The save and load touch only the local disk.

## Switch

`serverless.node.page_cache_keep`, default false. The cost is the save's time at stop (sync of the slabs and an index of about 22 bytes a page plus the file keys) and pages of deleted indices lingering on the disk until evicted; the gain needs a disk that outlives the process, which only a deployment knows it has. The operator turns it on for persistent cache volumes only.
