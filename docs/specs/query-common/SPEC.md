# Query: common terms

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds the deprecated `common` query (`crates/reader/src/dsl/queries/common.rs`), ported from `CommonTermsQueryBuilder` at OpenSearch 3.10.0 over the engine's `CommonTermsQuery` (lucene-rust #685), which the searcher rewrites against the shard's document frequencies. It was refused as not supported.

## Acceptance criteria

- AC-1: the query is read as `fromXContent` reads it, with OpenSearch's defaults (`cutoff_frequency` 0.01, both operators OR, no minimums) and messages: two fields ("[common] query doesn't support multiple fields, found [a] and [b]"), an unknown parameter or object ("[common] query does not support [slop]"), an unknown or non-value key in the `minimum_should_match` object, a bad operator, a missing text ("text cannot be null") or field ("field name is null or empty"). A plain `minimum_should_match` is the rare terms'; `disable_coord` is ignored; a null parameter, known or not, is passed over and an array's values are read in turn, as Java's loop reads them; a null inside the `minimum_should_match` object is refused.
- AC-2: the built query is the engine's `CommonTermsQuery` over the text's terms on the field (the field's search analyzer: a keyword field's text is one term, a pinned field's terms are its analyzer's, an unmapped field's the standard analyzer's), with each operator as its occur, the cutoff, and each `minimum_should_match` spec as `ExtendedCommonTermsQuery` reads it, as a table of minimums for every count of terms, computed only for an optional group of a text of two terms or more, as Java computes it. Its field is scored, and it is rewritten against the shard on every search path, the sorted, `min_score` and `terminate_after` ones included. Refused: an `analyzer` other than `standard` (as not supported), a field of a type this node does not search (a keyword with a normalizer, as `match` refuses it), more than 2,048 tokens (`too_many_clauses`: past what two frequency groups' `BooleanQuery.Builder` hold), more than 1,025 distinct terms (the searcher's nested clause limit, with its message), a spec that is not a number (`number_format_exception`).
- AC-3: on a shard of three segments, rare terms are required and frequent ones only score (a rare and a frequent word find exactly the rare word's documents, scored as a `match` on it); two rare words find either, or none under `low_freq_operator: and` or a 100% minimum; only frequent words are all required unless a `high_freq` minimum says otherwise; a count cutoff above every frequency makes every word rare; a sorted, `min_score` or `terminate_after` search finds the same documents.

## Test plan

AC-1, AC-2 and AC-3 by `crates/reader/src/dsl/queries/common_tests.rs`, AC-3 on a three-segment shard on the emulator against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the query was dispatched: all 5 tests failed.

## S3 request budget

None added: document frequencies come from the term dictionaries of the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Memory: the query holds at most 2,048 terms, at most 1,025 of them distinct, and each minimum table one entry more than its terms.

Differs from OpenSearch:
- No `Warning` header: OpenSearch marks the whole query deprecated, and this node sends no deprecation warnings.
- A `minimum_should_match` spec of an optional group is read for every count up front, so a spec that does not parse is refused even where Java, which reads it at rewrite, never would: a group with no terms on the shard, or a conditional spec (`2<x`) at a count it never reaches.
- The clause limits are checked on the text, not per frequency group: Java refuses a group of more than 1,024 clauses, so it refuses some texts of 1,025 to 2,048 tokens that this node answers, depending on the shard's frequencies; and the distinct-term limit is per `common` query, where Lucene counts the leaves of the whole search (two `common` queries of 1,000 terms each).
- Refused, though OpenSearch answers: a named analyzer other than `standard`; an analyzer that does not exist is refused as not supported rather than with `query_shard_exception` "[common] analyzer [x] not found".
- An unmapped field, or a numeric, date or boolean one, is analysed by the standard analyzer, where Java uses the index's default search analyzer or the keyword analyzer; on a field without these terms no document matches either way, but the terms counted against the limit differ.
- A structure as the short form's text is refused with `parsing_exception` "Can't get text on a START_ARRAY", where Java throws `IllegalStateException` with the location appended.
- A number as the text is analysed as written (`1.50`), where Java analyses the parsed number's form (`1.5`).
