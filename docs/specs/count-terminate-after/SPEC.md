# Count query cutoff

OpenSearch accepts `terminate_after` on count requests to stop collecting matches on each shard. Use the existing search collector and coordinator reduction and expose their termination result on the count response.

## Acceptance criteria

- AC-1: A positive `terminate_after` applies per shard and reports `terminated_early`. Reaching the cutoff at a segment boundary terminates before another segment, even when that segment has no matches. Where the unscored collector can count a whole visited segment from its metadata, that count can exceed the cutoff.
- AC-2: An omitted or zero cutoff returns the exact count and omits `terminated_early`. With a positive cutoff and no selected shards, stock includes `terminated_early: null`.
- AC-3: Negative values and unparseable integers return the stock 400 error. Body keys other than `query` are rejected by presence. Body and `min_score` errors precede cutoff errors, which precede unused URL parameter errors.
- AC-4: The cutoff changes neither which shard references the count opens nor how they are resolved. A warm count still makes zero object-store requests.
- AC-5: Score-filtered counts apply `min_score` before incrementing the cutoff, in bounded scoring windows. A zero-size `_search` uses the same collector, including its termination flag, and returns an empty hits array. A `from` within the result window does not change the count.

## Test plan

Check the stock 3.10.0 wire response with omitted, zero, small and large cutoffs. Cover an empty result, a missing index ignored on a positive cutoff, invalid inputs, and a count over two emulator-backed shards.

## Source

[OpenSearch 3.10.0 RestCountAction](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/search/RestCountAction.java).
- AC-6: Count uses the resolved index after alias expansion or after unavailable indices are removed. Document- and field-level scope is derived from that resolved index.
