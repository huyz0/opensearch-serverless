# Writable branches from a sealed deployment

A sealed base is a published deployment prefix removed from all writers and
collectors. Fork a whole cluster or a named index into an independent store
prefix. Keep the base immutable and create a sibling for continued production
writes. A branch opens through the ordinary node roles. No live register
from the original deployment may become an inherited reference.

## Acceptance criteria

- AC-1: Creating a cluster branch publishes one small control record without listing, reading or rewriting any of ten million index descriptors. A competing create cannot replace an existing branch.
- AC-2: Cluster views inherit index metadata and published files while hiding node-local state. Index views expose only the requested index. Branches own subsequent writes and cannot modify or purge the base.
- AC-3: Cold reads, register CAS and deletion survive restart. An inherited key deleted locally stays hidden. Concurrent first writes have one winner.
- AC-4: Normal WAL creation, segment upload and steady-state manifest swaps add no S3 requests. Compare emulator operation counts against the unwrapped store.
- AC-5: A node opens a named branch at bootstrap. Test search, writes, independence and graceful restart on the filesystem test store over localhost.
- AC-6: Listing merges the inherited and local key spaces with bounded pages and no duplicate or resurrected names.
- AC-7: Reject unsealed forks, direct startup on sealed prefixes and pack writer names already in use at the source. Only retired children can be purged. Preserve the base and the retired name.

## Limits

The consistent cut is an externally sealed prefix. The catalog stores one
pointer per branch. Cold reads may probe two namespaces. Branch-local GC
cannot delete base data. No wall-clock PITR or live uncoordinated snapshot
is implied. Base retirement requires all users to have drained.
