# Query: `combined_fields`

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds a `combined_fields` query (`crates/reader/src/dsl/queries/combined_fields.rs`), ported from `CombinedFieldsQueryBuilder`'s parser, `doToQuery` and its `Builder` at OpenSearch 3.10.0. The listed entries are folded as `QueryParserHelper.parseFieldsAndWeights` folds them (a name listed again keeps its later weight, multiplied by the earlier one only when the later entry has no `^`), then resolved as `multi_match` resolves them (patterns, unmapped names dropped; a pattern now also leaves out a `geo_point`, as `resolveMappingField` drops a field whose `termQuery` throws, for `multi_match` too); every one must be a `text` field and all must share a search analyzer. The text is analysed once, with that analyzer, and each term becomes one engine `CombinedFieldQuery` (lucene-rust, BM25F) over every field, combined with the operator; a position with synonyms is a boolean of one `CombinedFieldQuery` a synonym, as `newSynonymQuery` builds it, and `minimum_should_match` applies to the outer boolean. No term, or no field, matches nothing.

The search now opens the norms of every field a `CombinedFieldQuery` scores (`search_query_fields.rs`): without them each document's length read as 1. Highlighting a search whose query holds a `combined_fields` query is refused as not supported: the engine's highlighter does not read its terms yet, and would answer with no highlight.

## Acceptance criteria

- AC-1: `query`, `fields` (one string or an array, entries read as `text()` reads them), `operator`, `minimum_should_match` (a string, number or boolean; null clears it), `boost` and `_name` are read with OpenSearch's defaults; an unknown field, a value of the wrong kind and a missing `query` are refused with `ConstructingObjectParser`'s messages, and a failure inside a field's parser (a weight that is not a number, a null entry, an operator that is not `or` or `and`, a `boost` that is not a number) is wrapped as `[combined_fields] failed to parse field [<name>]` with the inner failure as its cause; a weight is read with Java's float syntax (`2f` is 2, `inf` is refused), and a nested array entry is refused with `parseArray`'s "expected value but got [START_ARRAY]".
- AC-2: the built query is a boolean of one `CombinedFieldQuery` a term over every resolved field with its weight, under `SHOULD` for `or` and `MUST` for `and`, with the minimum of `minimum_should_match`; a single position of synonyms is the boolean of its synonyms, and a synonym position among several is an inner boolean under the operator.
- AC-3: a resolved field that is not `text` is refused with "Field [f] of type [t] does not support [combined_fields] queries", fields with different analyzers with "All fields in [combined_fields] query must have the same search analyzer", and a weight under 1 with "weight must be greater or equal to 1" (only when there is a term); more than 1,024 term-field pairs in one `combined_fields` query are refused with `too_many_nested_clauses`. A name listed twice takes Java's weight (`["t^3","t"]` weighs 3), and a pattern leaves out a `geo_point` field.
- AC-4: on a shard of three segments, `combined_fields` over one field of weight 1 scores every hit as `match` on that field does (within 1e-6); over two fields of weight 1 every match of the term once scores BM25F's value computed by hand (lengths 2 + 2, average 4, document frequency the larger field's); over two fields it matches every document with the term in either, a document whose term is in the field weighed 2 scores above one whose term is in the other, and with equal weights every match of the term once scores the same. Highlighting a search with the query is refused with a 400.

## Test plan

AC-1 to AC-4 by `crates/reader/src/dsl/queries/combined_fields_tests.rs` and `combined_fields_search_tests.rs`, with a pinned analyzer that makes synonyms for AC-2 and searches of a three-segment shard on the emulator for AC-4. Red before the query was dispatched: 7 of 7 failed. The review fixes were each seen red with the fix reverted (the weight fold and the `geo_point` pattern, the norms and the highlight refusal: 3 tests). AC-4 first failed with the one-field score 1.406 against `match`'s 1.119, which found the norms the search did not open.

## S3 request budget

None added: the terms, postings and norms are read from the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

An analysis that makes a token graph (a multi-term synonym) is refused as not supported, where OpenSearch builds `analyzeGraphBoolean`'s query. The synonyms of one position are the engine's `SynonymQuery` terms, sorted by term rather than in the analyzer's order, so their clauses sum in another order and a score can differ in the last bit. The resolved fields are checked in the order listed rather than in Java's `HashMap` order, so with two bad fields the one named in the refusal can differ.

Also not served as OpenSearch serves it: a text field with an explicit `"analyzer": "standard"` beside one with none is accepted, where OpenSearch's analyzers differ by name (`standard` and `default`) and it refuses the pair, because this node's mapping records both as the standard analyzer. Fields with norms and fields without are not refused as Lucene's `validateConsistentNorms` refuses them, since this node's mapping does not read `norms`. The clause limit counts each `combined_fields` query on its own and counts a repeated term each time; Lucene counts across the whole query after `BooleanQuery.rewrite` merges repeated optional clauses.

Reviews: two independent reviews, neither blocking. Both found the weight of a name listed twice. One found the nested-array message, a test that relied on a duplicate key (which OpenSearch refuses), a two-field test that could not see a field's norms missing, and repeated terms counted toward the clause limit. The other found highlighting answering with no highlight, a pattern including a `geo_point`, Java's float syntax for weights, the `standard` and `default` analyzer pair, mixed norms and the whole-query clause count. Fixed with tests: the weights, the message, both tests, highlighting (refused), the pattern and the float syntax; the rest are recorded above.
