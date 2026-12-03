# `collect_mode` of `terms` and `multi_terms`

## Serves

Clients and saved visualisations set `collect_mode` on a `terms` aggregation (`breadth_first` is a common tuning hint), and this node refused it as not supported. It only changes how OpenSearch collects sub-aggregations, never the answer: `TermsAggregator` keeps the aggregations an order reads out of deferral, so both modes give the same buckets.

## Change

`terms` (keyword and numeric) and `multi_terms` read `collect_mode` as `SubAggCollectionMode.parse` does at OpenSearch 3.10.0 and drop it:

- `depth_first` and `breadth_first` are accepted, matched exactly (case-sensitive), as the `ParseField`s match.
- Any other string fails the parse with `[terms] failed to parse field [collect_mode]` caused by `parse_exception` "no [collect_mode] found for value [<value>]".
- A value that is not a string fails with `[terms] collect_mode doesn't support values of type: <token>` (`ValueType.STRING`).

The shard answers as before. A keyword `terms` at the top of a request already serves its bucket sub-aggregations breadth first ([keyword-terms-bucket-subs](../keyword-terms-bucket-subs/SPEC.md)), whichever mode is asked.

No S3 request, CPU or memory changes: the option is parsed and discarded.

## Acceptance criteria

- AC-1: a `terms` and a `multi_terms` with `collect_mode` `depth_first` or `breadth_first` parse.
- AC-2: an unknown mode, a mode in another case, and a number are refused with Java's messages.
