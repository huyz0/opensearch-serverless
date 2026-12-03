# A query's range bounds a histogram's buckets

## Serves

A `date_histogram` (or `histogram`) whose sub-aggregations hold sketches reserves memory for every bucket its field's span allows. On a long-lived index the span covers years, so a Dashboards request such as a Unique Count split by a 1-minute `date_histogram` over the last 15 minutes was refused with a 429, though it makes 15 buckets. Dashboards always sends the time range as a `range` filter on the histogram's field.

## Change

The bucket bound of a `histogram` or `date_histogram` of an integer, `long` or `date` field (`keyed_subs::span_buckets`) now intersects the span from the segments' doc-values metadata with the range the search's query requires of the field (`bucket/query_ranges.rs`):

- A `range` on the field required by the query: the query itself, a `bool`'s `must` and `filter` clauses (intersected), a named query. `should` and `must_not` clauses bound nothing.
- The bounds are read as `RangeQueryBuilder.doToQuery` reads them: date math and rounding at the search's instant (`now_millis`, set once for every shard), with the range's format and time zone; a long or integer field's bounds as the query parses them. A `now` bound with no instant set is not used.
- Only for a field no document of the shard holds more than one value of (each segment's sorted-numeric doc values hold as many values as documents). A `range` matches a document by any of its values, and the histogram buckets all of them, so on a multi-valued field the query bounds nothing.
- When the metadata gives no span (block-encoded doc values), the query's range alone bounds it. An empty intersection reserves no bucket.
- A `global` aggregation sees every document whatever the query: below one, the query's ranges are not used.

No blob request is added: the query is already parsed and the metadata already in memory. The CPU is one walk of the query's top-level clauses for each histogram at reservation time.

## Acceptance criteria

- AC-1: a required `range` on the field bounds it; `bool` `must` and `filter` ranges intersect; `should`, `must_not`, another field, a non-range query and a decimal field give no bound; an empty range gives a least value above the greatest.
- AC-2: a date range's date math and rounding are read at the search's instant; without one, a `now` bound is not used, and an absolute date is.
- AC-3: a histogram under a range filter reserves for the buckets the range crosses (11 for 10 to 19 at interval 1, where the span alone allows 257), and none for a range outside the segments' values. Under a query, the bound is never below the buckets the search makes, including over a multi-valued field whose documents hold values outside the range.
- AC-4: below a `global`, the query does not narrow the reservation; below a `filter`, it does.
