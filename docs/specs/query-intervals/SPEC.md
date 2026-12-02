# Query: `intervals`

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds an `intervals` query (`crates/reader/src/dsl/queries/intervals.rs`), ported from `IntervalQueryBuilder` and `IntervalsSourceProvider` (its `match`, `any_of` and `all_of` rules and `IntervalFilter`) at OpenSearch 3.10.0, over the engine's `IntervalQuery` and `IntervalBuilder` (lucene-rust). A `match` rule analyses its text with the field's search analyzer (a pinned one through the pin, else the standard analyzer) and combines the terms in its mode (`ordered`, `unordered`, `unordered_no_overlap`) within `max_gaps`; `any_of` is a disjunction of its rules, `all_of` combines them as `IntervalBuilder.combineSources` does; a filter (`containing`, `contained_by`, `not_containing`, `not_contained_by`, `overlapping`, `not_overlapping`, `before`, `after`) applies another rule's intervals to a rule's. `use_field` analyses with that field and reads its positions in its place.

A `script` filter and an `analyzer` other than `standard` are refused as not supported. The `prefix`, `wildcard`, `regexp` and `fuzzy` rules were refused here too; they are served since [query-intervals-terms](../query-intervals-terms/SPEC.md).

## Acceptance criteria

- AC-1: the outer object is read as `IntervalQueryBuilder.fromXContent` reads it: one field holding one rule, `boost` and `_name`, with its messages ("Expected [FIELD_NAME] but got [..]", "Only one interval rule can be specified, found [a] and [b]", "Missing intervals from interval query definition", "Unknown interval type [x], expecting one of [match, any_of, all_of, prefix, wildcard, regexp]"). Each rule is read as its `ConstructingObjectParser` reads it: `match` (`query` required, `max_gaps` default -1, `ordered` deprecated and winning over `mode`, `mode` read case-insensitively and defaulting to `unordered`, `analyzer`, `filter`, `use_field`), `any_of` and `all_of` (`intervals` required, an object or an array of single-rule objects; `all_of` also `mode`, `ordered`, `max_gaps`, `filter`); an unknown field, a value of the wrong kind and a missing required field get the parser's messages, a failure inside a field's parser is wrapped as `[<rule>] failed to parse field [<name>]` with its cause, and a bad `mode` fails the build with "no mode can be parsed from ordinal <x>" as its cause.
- AC-2: the built query is the engine `IntervalQuery` of the field over the tree Java builds: a `match` rule is `IntervalBuilder.analyzeText` of its text in its mode (a term, a phrase, an ordered, unordered or no-overlap combination, each under `maxgaps` unless gaps are -1), wrapped in `fixField` for `use_field`; `any_of` is `or` of its rules; `all_of` is `combineSources` of its rules, refused with "Too many disjunctions to expand" when ordered with `max_gaps` 0 past the clause limit; each filter type wraps the rule with its `Intervals` function, and an unknown filter type is refused with "Unknown filter type [x]" when built.
- AC-3: an unmapped field, or an unmapped `use_field` of any rule outside a filter (Java's `extractFields`), matches nothing; a field that is not `text` is refused with "Can only use interval queries on text fields - not on [f] which is of type [t]", and one with `index: false` with "Cannot create intervals over field [f] with no positions indexed". A query whose terms, counted as Lucene's clause-count visitor counts them, pass 1,024 is refused with `too_many_nested_clauses` ("Query contains too many nested clauses; maxClauseCount is set to 1024"); the count is checked at every rule, filter and combination while the tree is built, and an `unordered_no_overlap` fold's count is computed before the fold, so no request builds a tree that doubles with its nesting.
- AC-4: on a shard of three segments, a `match` rule finds exactly the documents whose field holds the words as the mode asks (ordered with no gaps is the phrase; unordered within a gap limit), `any_of` the union and `all_of` the combination, and `not_containing` removes the documents whose match holds the filter's word; scores are the engine's interval score (the minimum-interval-width frequency through the saturation pivot).

## Test plan

AC-1 to AC-3 by `crates/reader/src/dsl/queries/intervals_tests.rs`, comparing each built tree with Lucene's printed form (`before` and `after` print as Lucene builds them, `containedBy` over an extended offset); AC-4 by `intervals_search_tests.rs` on a three-segment shard on the emulator, checked against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the query was dispatched: 9 of the 11 tests matching `intervals` failed. Highlighting is refused, as for `combined_fields`: the engine's highlighter does not read an interval query's terms.

## S3 request budget

None added: the terms and positions are read from the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Memory: the engine copies a subtree where Java shares it. With every rule, filter and combination held to 1,024 terms before the next is built, the largest transient tree is a phrase over disjunctions (`all_of` ordered with `max_gaps` 0), which pulls each disjunct up before its count is checked: at most 1,024 alternatives of at most 1,024 terms, refused once built. An unmapped `use_field` inside a filter is refused with an illegal argument where Java fails on a null field type. `index_options` of `docs` or `freqs` is not read by this node's mapping, so such a field is not refused as Java refuses it. Execution of every filter type is the engine's, tested there; the search test here covers `before`, `after`, `containing` and `not_containing` on two-word documents. Reviews: two independent reviews; both blocked on a tree that grew exponentially with nesting (fixed by the clause count, with tests), and found the unindexed field and the filter's `use_field` (fixed); the rest is recorded here.

An `unordered_no_overlap` combination of more than 11 sources is refused (the tree doubles with each source; Java builds it and pays the same when it iterates). A named `analyzer` other than `standard` is refused, where OpenSearch would use it (or the field's analyzer, for a name the index does not define). The deprecation warning OpenSearch sends for `ordered` is not sent.
