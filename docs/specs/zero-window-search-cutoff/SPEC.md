# Early termination with a zero hit window

A search with size zero can still count matches and report early termination. OpenSearch checks the cutoff once per shard as each segment is entered and before each match is collected. Some queries can return an exact segment count from metadata even when the collector stops partway through the segment.

## Acceptance criteria

- AC-1: A supported zero-window search reports an empty hits array and the stock early-termination flag, including when the cutoff is reached before a later segment. A positive offset still receives its result window validation.
- AC-2: Match-all, exact term, field existence, point range, and their supported Boolean combinations use the same available whole-segment counts as stock. A function score with no score floor uses the wrapped query count.
- AC-3: Collapse and rescore do not expand a zero-window cutoff into a hit collection. A query-level minimum score counts only documents at or above that threshold.
- AC-4: The zero-window collector reserves its query and segment scratch without reserving hit slots. A point set is charged against indexed point cardinality, including multiple values per document, and uses the same cached metadata as the query path.

[OpenSearch QueryPhase and TopDocsCollectorContext](https://github.com/opensearch-project/OpenSearch/tree/3.10.0/server/src/main/java/org/opensearch/search/query).
