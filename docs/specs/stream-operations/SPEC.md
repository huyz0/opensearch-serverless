# Bounded stream, task and clone operations

## Acceptance criteria

- AC-1: Named and global GET stream stats walk live commit counts in pages of 1–16 shards. Never synthesize a timestamp or a short sum. A stable catalog can be walked to completion. Detect a changed stream mid-page.
- AC-2: POST /_data_stream/_modify atomically publishes one stream's detachments and refuses attachment without ownership evidence. Preserve write index, rollover generation and data. Validate all actions before publication.
- AC-3: Reject tenant scopes, cross-stream ownership, patterns, invalid actions, oversized pages and protected writes. Meter discovery, commits and descriptor changes on the emulator. No idle work.
- AC-4: Background delete, update and reindex share a bounded rate across their slices. Change it on the owner node without touching storage. Wake immediately on cancellation or speedup. Enforce action and task owner checks.
- AC-5: Test monotonic debt accounting before page acquisition, no charge for unlimited tasks, and live and completed task status. Document the burst and owner-node restrictions.
- AC-6: An explicit byte ceiling bounds named clone from one write-blocked object-store shard. Refuse before writing if over budget. Copy into a new UUID through marked restore and preserve source data.
- AC-7: Clone a selected shallow index only if the captured files still match after target marker publication. Abort a stale clone and prove successful clones restore after the original snapshot is deleted.
