# Query: span queries

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules (no request that scales with documents or shards).

## Change

`oss-reader` reads and builds the span queries (`crates/reader/src/dsl/queries/spans.rs`, `spans_build.rs`): `span_term`, `span_near` (with `span_gap` clauses), `span_or`, `span_not`, `span_first`, `span_containing`, `span_within` and `span_field_masking` (also named `field_masking_span`), ported from their builders at OpenSearch 3.10.0 over the engine's span queries (lucene-rust `SpanNode`). `span_multi` was refused here; it is served since [query-span-multi](../query-span-multi/SPEC.md).

## Acceptance criteria

- AC-1: each query is read as its builder's `fromXContent` reads it, with OpenSearch's defaults (`slop` 0, `in_order` true, `pre`/`post` 0 or both `dist`, a negative distance floored at 0, `boost` 1) and messages: a missing clause ("span_near must include [clauses]", "span_not must have [include] span query clause", "span_first must have [end] set for it", "inner clause [big] cannot be null.", "span_field_masking must have [field] set for it", ...), an unknown key ("[span_near] query does not support [x]"), two fields in `span_term` or `span_gap`, `dist` with `pre` or `post`, a negative `end`, a clause that is not a span query ("span_near [clauses] must be of type span query") and a nested clause with a boost other than 1 ("... as a nested span clause can't have non-default boost value [2.0]").
- AC-2: the built query is the engine span tree Lucene builds, printed as Lucene prints it (`spanNear([t:a, SpanGap(t:2), t:b], 1, true)`, `spanOr(..)`, `spanNot(.., 1, 2)`, `spanFirst(.., 2)`, `SpanContaining(..)`, `SpanWithin(..)`, `mask(u:c) as t`); a near query of one clause is that clause; a `span_term` on a text or keyword field is the field's term and on an unmapped field the value's bytes; clauses on different fields are refused with Lucene's and the builders' messages ("Cannot add clause u:b to SpanNearQuery for field t", "[span_near] clauses must have same field", "Gaps can only be added to ordered near queries", "Clauses must have same field.", "big and little not same field"). A tree of more than 1,024 terms is refused with `too_many_nested_clauses`.
- AC-3: on a shard of three segments, each query finds exactly the documents whose words are so arranged (an ordered near query is the phrase and its reverse finds none; `span_first` by its end; `span_not` by `pre`; `span_containing` and `span_within` of a phrase and its word; a masked field's positions read beside another field's), and a single `span_term` scores exactly as the `term` query does.
- AC-4: the highlighter marks a span query's terms.

## Test plan

AC-1 by `crates/reader/src/dsl/queries/spans_tests.rs`; AC-2 and AC-4 by `spans_build_tests.rs`, comparing each built tree with Lucene's printed form; AC-3 by `spans_search_tests.rs` on a three-segment shard on the emulator, checked against the documents' words computed independently (`oss_testkit::index::doc_words`). Red before the queries were dispatched: all 8 tests matching `spans` failed.

## S3 request budget

None added: terms and positions are read from the segments the search already has open, through the page cache. No LIST, HEAD or PUT. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it.

## Risks

Memory: the tree is bounded by the body's recording, and its terms by the clause limit, checked once on the whole tree (span nodes are not copied while built, unlike interval sources). Refused where OpenSearch answers: a `span_term` on a field that is neither text nor keyword (Java names the query class it cannot extract a term from), a `span_gap` outside a `span_near` or as its only clause (Java fails while building), a `_name` on a clause inside a span query, and `span_multi`. A `wrapper` holding a span query is read where a span clause is expected, where Java refuses it as not a span query. OpenSearch's deprecation warning for `field_masking_span` is not sent. The clause limit is held per span query, not over the whole query (as for `intervals`), so a `bool` of two span queries of 600 terms each is answered where Java refuses it. Nesting depth is bounded only by the JSON depth limit, as for `bool`; a span clause nests in fewer stack frames' budget than `bool` (provisional, debug build: 120 levels of `span_first` parse on a 2 MiB stack, 140 overflow), so a cap on query depth is a follow-up for every compound query.

Reviews: two independent reviews, neither blocking. Both found `span_within` reporting a missing clause as `span_containing` does (fixed: a `parsing_exception`, "span_within must include [big]"); one found `span_gap` skipping a container Java walks into (fixed), mislabelled allocation comments (fixed) and untested branches (tests added: `end` 0, empty field names, a leading gap, field mismatches in `span_not` and `span_within`, `post`, unknown keys); the depth, deprecation and whole-query limit are recorded above.
