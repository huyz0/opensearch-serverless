# Range queries on text and keyword fields

## Serves

A `range` query on a `text` or `keyword` field was refused ("a range query on the string field ... is not supported by this node yet"), in `range`, in `query_string` and inside `span_multi`. Invariant: I-13 (REST matches OpenSearch 3.10.0).

## Change

- **`range`** on a `text` or `keyword` field builds a `TermRangeQuery` over the field's indexed terms, as `StringFieldType.rangeQuery` does (`KeywordFieldType.rangeQuery`'s `IndexOrDocValuesQuery` matches the same documents), constant-scored by the default rewrite. A bound is the text Java's `toString` gives the value Jackson read: a string as written, an integer as written, a decimal as `Double.toString`, a boolean as `true` or `false`. Bounds are not analysed.
- **`query_string`** ranges (`[a TO c}`, `>=b`) on a `text` or `keyword` field take each bound through the field's search analyzer's `normalize`, as `QueryStringQueryParser.getRangeQuerySingle` does: a text field lowercases, a keyword field keeps the bound. With `analyzer: standard` that analyzer normalizes every field's bounds (`forceAnalyzer`), so a keyword's are lowercased too; the same now holds for a regexp or fuzzy term on a keyword field, which kept its term as written; a prefix or wildcard keeps a keyword's term, as Java's `prefixQuery` and `normalizedWildcardQuery` do.
- **`span_multi`** over a `range` on a `text` field is the span form of that `TermRangeQuery`, every term expanded (`SpanBooleanQueryRewriteWithMaxClause`).

- **Still differs:**
  - `span_multi` over a `range` on a `keyword` field stays refused; with doc values (the default) Java's `IndexOrDocValuesQuery` is not a `MultiTermQuery` and fails there with its own message, and without them Java serves it.
  - A `query_string` range on a text field that pins an analyzer stays refused, as its wildcard and fuzzy terms are; Java normalizes the bounds with that analyzer.
  - A keyword field with a `normalizer`, or not indexed, stays refused, as it is for other queries on this node.
  - `relation`, and `format` or `time_zone` on a field that is not a date, stay refused as before; Java ignores the last two on a string field.
  - `search.allow_expensive_queries: false` is not read, so such ranges are never refused for it.

## Acceptance criteria

- AC-1: a `range` on a `keyword` field matches the documents whose value falls in the bounds by byte order, with each of `gt`, `gte`, `lt`, `lte` and an open end, every hit scored the boost; a numeric bound compares as its text.
- AC-2: a `range` on a `text` field matches the documents with any indexed term in the bounds, the bounds not analysed.
- AC-3: a `query_string` range on a `text` field lowercases its bounds and on a `keyword` field keeps them, unless `analyzer: standard` is named, which lowercases both, and a keyword's regexp and fuzzy terms, not its prefix or wildcard.
- AC-4: `span_multi` over a `range` on a `text` field matches as the range's terms do; over one on a `keyword` field it is refused.

## Test plan

- `crates/search/src/lucene_query_tests.rs`: the built query for each bound form and value kind.
- `crates/node/tests/it/string_range.rs`: end to end through the writer and a search.

## S3 request budget

None: query building only; the terms are read from segments the search already opens.

## Switch

None: each change serves what was refused, as Java does, and costs nothing for other queries.
