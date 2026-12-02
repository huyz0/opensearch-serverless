# Query: `more_like_this` over like texts

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds a `more_like_this` query whose `like` and `unlike` are texts (`crates/reader/src/dsl/queries/more_like_this.rs`, `more_like_this_words.rs`), ported from `MoreLikeThisQueryBuilder.fromXContent`, `#parseLikeField` and `#doToQuery`, and the like-text half of `MoreLikeThisQuery.rewrite`, `#handleUnlike` and `XMoreLikeThis.addTermFrequencies`, at OpenSearch 3.10.0.

The texts are analysed when the query is built, with the first field's search analyzer (the standard analyzer, a pinned analyzer, or a `keyword` field's whole value) or `analyzer: standard`: each like text's first 5,000 tokens, less stop words, words outside the length bounds (UTF-16 units) and words of the unlike texts, counted in the order first seen and handed on in the order Java's `HashMap` iterates them. Which words are interesting depends on the shard's document frequencies, so the engine's `MoreLikeThisSearch` (lucene-rust, `crates/lucene-search/src/mlt_search.rs`) picks them when the searcher rewrites the query: `tf * idf` with `ClassicSimilarity` over the shard's live documents, the document frequency the highest of the fields, at most `max_query_terms`, boosted by `boost_terms`, and the disjunction takes `minimum_should_match` (default `30%`).

A liked or unliked document (an object in `like` or `unlike`, by `_id` or as an artificial `doc`) is refused as not supported.

## Acceptance criteria

- AC-1: every parameter of `fromXContent` is read with OpenSearch's defaults (`max_query_terms` 25, `min_term_freq` 2, `min_doc_freq` 5, `minimum_should_match` `30%`, `fail_on_unsupported_field` true); a null value is skipped; a missing `like`, an empty `fields`, an unknown parameter or a parameter of the wrong shape, a `like` entry that is neither a value nor an object, and a `max_query_terms` of 0 or less are refused with OpenSearch's messages; a document in `like` or `unlike` is refused as not supported.
- AC-2: without `fields` a like text is refused with OpenSearch's message about `index.query.default_field`; a field whose mapped type is neither `text` nor `keyword` (a `geo_point` included) is refused with "more_like_this only supports text/keyword fields: [f]", or skipped with `fail_on_unsupported_field: false`, and an unmapped field or a `text` field that is not indexed is kept; when no field is left nothing matches; an `analyzer` other than `standard` is refused.
- AC-5: more than 1,024 like and unlike texts, more than 16,384 distinct words in the like texts, or more than 16,384 in the unlike texts, are refused with `illegal_argument_exception`; at those counts the query is served.
- AC-3: the words handed to the engine are the like texts' tokens counted across texts, in Java `HashMap` order, without stop words, words shorter than `min_word_length` or longer than `max_word_length`, or words of the unlike texts; only each text's first 5,000 tokens count; a `keyword` field's text is one word; the minimum for each clause count is `calculateMinShouldMatch` of the spec.
- AC-4: on a shard of several segments, the query matches and scores exactly as the disjunction of the words the shard keeps; with `max_query_terms: 1` the rarest word is the one kept; with the defaults, words seen once in the text match nothing.

## Test plan

AC-1 to AC-4 by `crates/reader/src/dsl/queries/more_like_this_tests.rs`: parse and build over a mapping, and searches of a three-segment shard on the emulator compared hit for hit and score for score with the equivalent `bool` query. Red before the query was dispatched: 7 of 7 failed; the limits test was written with the limits and seen red with the word limit removed. The engine's choice of words is tested in lucene-rust (`mlt_search_tests.rs`, against a brute-force oracle over an index with deletions).

## S3 request budget

None added: the words' document frequencies are read from the term dictionaries of the segments the search already has open, through the page cache, as any term query reads them. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Liked documents (`_id` items, artificial docs, `include`) are not served; they need term vectors or a re-analysis of the fetched source and are left to a later change. A `more_like_this` whose fields are all skipped matches nothing; OpenSearch drops it from an enclosing `bool`, so a `bool` holding only such a query matches everything there. Under `function_score` or a block join the engine does not rewrite the query yet and the search fails with an error rather than answering wrong (not tested here). The clause limit is the engine's fixed 1,024 rather than `indices.query.bool.max_clause_count`.

OpenSearch takes any number of texts and words; the AC-5 limits are this node's, so the words' map and their term-dictionary lookups stay bounded by a constant rather than by a multiple of the body. An `analyzer` other than `standard` is refused, where OpenSearch uses a built-in or the index's analyzer of that name and falls back to the field's for an unknown name. A conditional `minimum_should_match` is evaluated for every clause count the query can reach when it is built, so a spec malformed only past a count the shard never reaches is refused here and accepted by OpenSearch.

Document-level security: the words are chosen, and `min_doc_freq` and `max_doc_freq` applied, over the shard's document frequencies, which count documents a document-level view hides, as BM25's idf does for every query. Varying `min_doc_freq` reads a term's count in hidden documents more directly than a score does. Liked documents, which would read other documents, are refused.

Reviews: two independent reviews of the engine (lucene-rust #677) found no blocking issue. Of the two reviews here, one blocked on the unbounded count of distinct words (now AC-5) and one on `max_query_terms` checked at build with Lucene's message rather than at parse with OpenSearch's, and on the shared field check refusing a `geo_point` or a non-indexed field with its own messages; all three are fixed, with tests.
