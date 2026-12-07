# Snapshot status

Report the state of serverless snapshot captures through the OpenSearch 3.10.0 Snapshot Status API. Use the registers and immutable records already written by snapshot capture. [Shallow snapshot capture](../../adr/0042-snapshots-taken-shallow-first.md)

## Acceptance criteria

- AC-1: Register the four stock GET paths, including `/_snapshot/{repository}/{snapshot}/{index}/_status`. Authorize them as `cluster:admin/snapshot/status`. Respect path selectors and accept the stock query selectors, strict `ignore_unavailable` and manager timeouts. Apply the stock index selector validation before storage access.
- AC-2: When the request names snapshots, resolve the repository and read the named records by derived key. A missing repository is a repository error. A missing snapshot is a snapshot error unless `ignore_unavailable` is true. A missing selected index follows the same flag.
- AC-3: Return the stock `snapshots` envelope, with named records reporting repository, snapshot identity, state, global-state capture, and selected index and shard status. Report known file totals from recorded file metadata. The serverless snapshot formats do not record stock per-file transfer progress or per-shard timing. Report unavailable statistics without inventing transfer measurements.
- AC-4: A request without snapshot names reports running captures after their markers are published. Use a finite scan bound and require the exact marker to match the held register. A released register shadows a legacy record. Return an empty array when no matching captures are running.
- AC-5: Reserve metadata and response scratch before use. Bound record size, discovery pages, candidates and rendered shards. Make no writes, timer requests or reads of segment data for status. A concrete request makes no LIST.
