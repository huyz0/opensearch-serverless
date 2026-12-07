# Index delete-version retention

The writer uses the persisted `index.gc_deletes` time when it opens a shard, including after takeover or hibernation. Unspecified values keep the 60-second default. A delete remains visible to version checks through the configured age, and `-1` makes it immediately ineligible for version conflict checks. This affects only the in-memory version map. Lucene soft deletes and write-log retention follow their existing rules.

A settings update persists a new value, which a writer reads when it next opens the shard. An already-open writer retains its value until reopen. No per-request descriptor reads are added.

## Acceptance criteria

- AC-1: Flat and nested settings resolve a time and the immediate-expiry sentinel. Missing settings preserve the default.
- AC-2: A refreshed delete rejects an equal external version through the retention boundary, and stops rejecting it after expiry. Immediate expiry works even in the same clock tick.
- AC-3: Realtime GET hides a buffered delete past its retention, and a recreate cannot see the older live version.
- AC-4: An expired delete still protects sequenced replay from stale records before and after refresh.

## S3 request budget

No additional requests. The setting rides in the descriptor the writer reads at open.

## Switch

The index opts in by setting `index.gc_deletes`.

The version map keeps the existing minimum in-memory replay window for sequence identity even when version-conflict checks expire a delete sooner. Realtime GET observes buffered deletes regardless of retention, and sequenced replay uses the retained identity when rejecting stale records. The descriptor persists the setting. In-memory tombstones do not carry their original age across writer recovery; replay timestamps them when it applies them.

