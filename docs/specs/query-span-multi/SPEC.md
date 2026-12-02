# Query: span_multi

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds `span_multi` (`crates/reader/src/dsl/queries/span_multi.rs`), ported from `SpanMultiTermQueryBuilder` at OpenSearch 3.10.0 over the engine's span multi-term wrapper (lucene-rust `SpanNode::multi_term`), alone or as a clause of any span query. The engine's searcher holds the expanded span tree to its clause-count visitor's limit (lucene-rust #682).

## Acceptance criteria

- AC-1: `span_multi` is read as `fromXContent` reads it: `match` (a `prefix`, `wildcard`, `regexp`, `fuzzy` or `range` query, `case_insensitive` included), `boost` and `_name`, with its messages: "[span_multi] [match] must be of type multi term query" (a `term` query, case-insensitive or not, or any other query), "[span_multi] must have [match] multi term query clause" and "[span_multi] query does not support [x]".
- AC-2: the built query is the span tree Lucene builds, printed as Lucene prints it: `SpanMultiTermQueryWrapper(t:ap*)` for a `prefix` on a text field (its `case_insensitive` and boost not read, as `spanPrefixQuery` reads neither), `SpanMultiTermQueryWrapper(tag:a?c*)` for a `wildcard` and `SpanMultiTermQueryWrapper(t:/a.c/)` for a `regexp` (the inner boost dropped), `SpanMatchNoDocsQuery(f)` for an inner query on an unmapped field, and the wrapper inside `span_near`. A `prefix` on any field but text is refused with `MappedFieldType.spanPrefixQuery`'s message; an inner query's own refusal stands.
- AC-3: on a shard of three segments, `span_multi` of a `prefix`, `wildcard` or `regexp` finds exactly the documents holding a matching word, scored above zero, and inside an ordered `span_near` exactly those holding the two words in order.

## Test plan

AC-1, AC-2 and AC-3 by `crates/reader/src/dsl/queries/span_multi_tests.rs`, AC-3 on a three-segment shard on the emulator against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the query was dispatched: all 5 tests failed. The clause limit on the expanded tree is the engine's, tested there at its exact boundary.

## S3 request budget

None added: terms are expanded from the term dictionaries of the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Memory: the inner query is bounded by the body's recording; its expansion by the engine's count, which stops holding terms at 1,026.

Differs from OpenSearch:
- Java expands with `SpanBooleanQueryRewriteWithMaxClause`, failing at the 1,025th distinct term with a `RuntimeException` ("[...] exceeds maxClauseCount [ Boolean maxClauseCount is set to 1024]", a 500). The engine allows 1,025 terms and fails at 1,026 with `TooManyNestedClauses`' message, also a 500. The engine counts each span query's expansion alone, not the whole query.
- Refused, though OpenSearch answers: `fuzzy` (the engine has no fuzzy span source), `range` on a mapped field (on numbers Java fails too, with an `UnsupportedOperationException`; on strings the reader has no term range yet), a `prefix` with a top-terms `rewrite` (the reader refuses `rewrite` on prefix queries), and a `_name` on the `match` query.
- Not served: `index_prefixes`, so a prefix never becomes a masked term of the prefix field.
