# Bucket sub-aggregations of a keyword `terms`

## Serves

Dashboards' split-series charts send a keyword `terms` with a `date_histogram` under it (`terms(host, size 5) > date_histogram`), and other visualisations put a `histogram`, `range`, `filters`, `filter` or numeric `terms` there. This node refused every bucket aggregation under a keyword `terms` ([ADR 0022](../../adr/0022-nested-bucket-aggregations.md)).

## Change

A keyword `terms` at the top of a request serves its bucket sub-aggregations in two passes over the shard, as OpenSearch 3.10.0's `breadth_first` collect mode defers sub-aggregations to the kept buckets (`BestBucketsDeferringCollector`):

1. The first pass runs the `terms` with its other sub-aggregations (metrics, sketches, `top_hits`, nested keyword `terms`) and keeps the shard's best `shard_size` terms, in the order asked for, a metric order included.
2. The second pass runs the whole aggregation again, restricted to the kept terms through the engine's accepted-ordinals filter (the path `include` takes), with every sub-aggregation. Its buckets are the first pass's; `sum_other_doc_count` and `doc_count_error_upper_bound` come from the first pass, which saw every term.

A field with no more terms than `shard_size` (a `missing` term counted) keeps every term, so one pass with every sub-aggregation serves it with the same answer.

The engine then holds, and its 65,535-key limit counts, the kept terms times their sub-aggregation's buckets, as `search.max_buckets` counts buckets once they are pruned: 100 hosts with 2,880 half-minute buckets each keep 17 hosts (49,000 keys) where one pass would hold 288,000 and fail. A request whose kept buckets pass the limit still fails with `too_many_buckets_exception`.

Still refused: a bucket aggregation under a keyword `terms` that is itself under another aggregation, and an `order` of the `terms` through a bucket sub-aggregation (such as a `filter`'s document count).

## Cost

- **S3 requests:** none added. The second pass reads the doc values the first read, through files the shard holds open.
- **CPU:** a second pass over the query's matches when the field has more terms than `shard_size`. Measured in release on 70,000 documents in one segment with `match_all`, a 16-term field and a 700-bucket `histogram` under it (provisional, sandbox): 1.5 ms in one pass, 3.1 ms in two; the `terms` alone takes 0.3 ms. Filtering the second pass to the kept terms' postings was tried and measured slower (3.9 ms), so it is not done.
- **Memory:** reserved before the search (`keyword_subs::reserved`): the `terms` twice, and each bucket sub-aggregation's buckets under the `shard_size` kept terms (`nested_subs::reserved`).

No switch: the change replaces a refusal, so no served request runs slower.

## Acceptance criteria

- AC-1: under a top-level keyword `terms` with more terms than `shard_size`, a `histogram`, `range`, `filters` and numeric `terms` give each kept term the buckets of its own documents, equal to an oracle from the index's rule; the kept terms, `sum_other_doc_count` and `doc_count_error_upper_bound` equal those of the same `terms` with a metric sub-aggregation.
- AC-2: a field with no more terms than `shard_size` runs in one pass, and its buckets and their sub-aggregations equal the two-pass answer for the terms both keep.
- AC-3: ordered by a metric sub-aggregation, the kept terms and their metrics equal the `terms` without the bucket sub-aggregation, and each kept term's histogram is its own.
- AC-4: with `exclude`, a `missing` term that sorts before every term (so every ordinal moves up one) and `min_doc_count: 0` under a query, the kept terms are exactly the expected ones, zero-count terms and the `missing` term among them, the other count equals the plain `terms`', a zero-count term has an empty histogram, and the others match the oracle.
- AC-5: a bucket aggregation under a keyword `terms` under a `range` or under another keyword `terms`, and an `order` through a `filter` sub-aggregation, are refused as not supported.
- AC-6: 70,000 documents with a one-value-a-bucket `histogram` under a 16-term `terms` of `size` 2 are served (13 kept terms, 56,875 buckets); with `shard_size` 16 the same request fails with 503 `too_many_buckets_exception`.
- AC-7: opening a cold shard with no prefetch and searching makes as many requests with two passes as with one.
- AC-8: the reservation of a `terms` with a `histogram` beneath is the `terms`' own twice plus the histogram's under 13 kept terms.
- AC-9: over two shards, a `terms` of `size` 1 and `shard_size` 1 split by a yearly `date_histogram` answers the reduced body with the first pass's other count.
