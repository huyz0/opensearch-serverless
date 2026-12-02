# Query: common terms

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds the deprecated `common` query (`crates/reader/src/dsl/queries/common.rs`), ported from `CommonTermsQueryBuilder` at OpenSearch 3.10.0 over the engine's `CommonTermsQuery` (lucene-rust #685), which the searcher rewrites against the shard's document frequencies. It was refused as not supported.

## Acceptance criteria

- AC-1: the query is read as `fromXContent` reads it, with OpenSearch's defaults (`cutoff_frequency` 0.01, both operators OR, no minimums) and messages: two fields ("[common] query doesn't support multiple fields, found [a] and [b]"), an unknown parameter or object ("[common] query does not support [slop]"), an unknown or non-value key in the `minimum_should_match` object, a bad operator, a missing text ("text cannot be null") or field ("field name is null or empty"). A plain `minimum_should_match` is the rare terms'; `disable_coord` is ignored; an array's values are read in turn, as Java's loop reads them.
- AC-2: the built query is the engine's `CommonTermsQuery` over the text's terms on the field (the field's search analyzer: a keyword field's text is one term, a pinned field's terms are its analyzer's, an unmapped field's the standard analyzer's), with each operator as its occur, the cutoff, and each `minimum_should_match` spec as `ExtendedCommonTermsQuery` reads it, as a table of minimums for every count of terms. Its field is scored. Refused: an `analyzer` other than `standard` (as not supported), more than 1,025 distinct terms (the searcher's clause limit, with its message), a spec that is not a number (`number_format_exception`).
- AC-3: on a shard of three segments, rare terms are required and frequent ones only score (a rare and a frequent word find exactly the rare word's documents, scored as a `match` on it); two rare words find either, or none under `low_freq_operator: and` or a 100% minimum; only frequent words are all required unless a `high_freq` minimum says otherwise; a count cutoff above every frequency makes every word rare.

## Test plan

AC-1, AC-2 and AC-3 by `crates/reader/src/dsl/queries/common_tests.rs`, AC-3 on a three-segment shard on the emulator against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the query was dispatched: all 5 tests failed.

## S3 request budget

None added: document frequencies come from the term dictionaries of the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Memory: the query holds the text's terms, bounded by the body's recording, and refuses past 1,025 distinct ones; each minimum table holds one entry a term.

Differs from OpenSearch:
- No `Warning` header: OpenSearch marks the whole query deprecated, and this node sends no deprecation warnings.
- A `minimum_should_match` spec is read for every count up front, so a conditional spec whose later part does not parse (`2<x`) is refused even for a count Java never reaches.
- Refused, though OpenSearch answers: a named analyzer other than `standard`.
- A number as the text is analysed as written (`1.50`), where Java analyses the parsed number's form (`1.5`).
