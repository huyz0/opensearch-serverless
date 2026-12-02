# Query: span_multi

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds `span_multi` (`crates/reader/src/dsl/queries/span_multi.rs`), ported from `SpanMultiTermQueryBuilder` at OpenSearch 3.10.0 over the engine's span multi-term wrapper (lucene-rust `SpanNode::multi_term`), alone or as a clause of any span query. The engine's searcher holds the expanded span tree to its clause-count visitor's limit as the terms arrive, and rewrites a span wrapper under `function_score` or `nested` (lucene-rust #682, #683).

## Acceptance criteria

- AC-1: `span_multi` is read as `fromXContent` reads it: `match` (a `prefix`, `wildcard`, `regexp`, `fuzzy` or `range` query, `case_insensitive` included), `boost` and `_name`, with its messages: "[span_multi] [match] must be of type multi term query" (a `term` query, case-insensitive or not, or any other query), "[span_multi] must have [match] multi term query clause" and "[span_multi] query does not support [x]".
- AC-2: the built query is the span tree Lucene builds, printed as Lucene prints it: `SpanMultiTermQueryWrapper(t:ap*)` for a `prefix` on a text field (its `case_insensitive` and boost not read, as `spanPrefixQuery` reads neither), `SpanMultiTermQueryWrapper(tag:a?c*)` for a `wildcard` and `SpanMultiTermQueryWrapper(t:/a.c/)` for a `regexp` (the inner boost dropped), `SpanMatchNoDocsQuery(f)` for an inner query on an unmapped field (Lucene prints the reason in place of the field), `case_insensitive` wildcard and regexp as the wrapper of their automaton query, the outer boost on the span query, and the wrapper inside `span_near`. A `prefix` on any field but text is refused with `MappedFieldType.spanPrefixQuery`'s message; a field that pins an analyzer refuses `prefix`, `wildcard` and `regexp` as their plain queries do; an inner query's own refusal stands.
- AC-3: on a shard of three segments, `span_multi` of a `prefix`, `wildcard` or `regexp` finds exactly the documents holding a matching word, scored above zero, inside an ordered `span_near` exactly those holding the two words in order and none in the reverse order, and the same documents under `function_score` and `bool`.

## Test plan

AC-1, AC-2 and AC-3 by `crates/reader/src/dsl/queries/span_multi_tests.rs`  AC-3 on a three-segment shard on the emulator against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the query was dispatched: all 5 tests failed. The clause limit on the expanded tree is the engine's, tested there at its exact boundary, across wrappers and as terms arrive; the test kit's shards hold too few distinct words to reach it here.

## S3 request budget

None added: terms are expanded from the term dictionaries of the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Memory: the inner query is bounded by the body's recording; its expansion by the engine's count, which refuses the span tree as terms arrive once its wrappers hold 1,026 (a top-terms wrapper counting at most its size).

Differs from OpenSearch:
- Java expands with `SpanBooleanQueryRewriteWithMaxClause`, failing at the 1,025th distinct term with a `RuntimeException` ("[...] exceeds maxClauseCount [ Boolean maxClauseCount is set to 1024]", a 500). The engine allows 1,025 terms and fails at 1,026 with `TooManyNestedClauses`' message, also a 500. The engine counts each span query's expansion alone, not the whole query.
- Refused, though OpenSearch answers: `fuzzy` on a mapped field (the engine has no fuzzy span source; on an unmapped one it matches nothing, as in Java), `range` on a mapped field, even one whose range misses the shard's values (on numbers Java fails too, with an `UnsupportedOperationException`; on strings the reader has no term range yet), any `rewrite` on the inner query (the reader refuses it on prefix, wildcard and regexp), a `_name` on the `match` query, and arrays Java's loop skips (`"boost":[2]`).
- The span tree is counted alone, not with the rest of the query; a span wrapper under a wrapper other than `function_score`, `nested` or the boolean and constant-score ones is not rewritten by the engine yet.
- Not served: `index_prefixes`, so a prefix never becomes a masked term of the prefix field.
