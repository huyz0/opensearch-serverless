# Percolator: extracted terms and the candidate query

## Serves

Slice 2 of [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md), and the amendment's unmapped-field refusal. It follows [query-percolate](../query-percolate/SPEC.md). Invariants: I-13 (REST matches OpenSearch), ADR 0004 (bounded memory), and the S3 cost rules.

## Change

Four parts land in the order A, B, D, C, one PR each. The order matters. A reader that takes only `failed` as candidates misses every stored query a narrowing writer marks `complete` or `partial`, so the candidate query (part B) ships before the writer writes the new fields (part C). The strict field mode (part D) ships before C, so no stored query C narrows was built over a field the mapping lacks.

### A. The `QueryAnalyzer` port

It lives in `crates/reader/src/percolate_analyze/` and is pure code; nothing is wired to it yet. It is ported from `QueryAnalyzer` (modules/percolator) at 3.10.0.

The walk runs over the reader's built `Clause` the way Lucene's `visit` walks the matching Java query, and Java's `ResultBuilder` receives what it reports.

- **`Boolean`:**
  - All `must` clauses share one MUST sub-visitor. Then come the FILTER sub-visitor, the SHOULD one and the MUST_NOT one, in Lucene's `Occur` order.
  - Each `getSubVisitor` takes `verified` from the parent, so a `must_not` unverifies the result. Java overwrites the flag, so a later sibling with a verified parent re-verifies a span near or a `min_score` (`bool{must:[span_near], filter:[term]}` comes out verified in Java). The port departs conservatively: an unverified parent unverifies for good.
  - Duplicate `filter` and `must_not` clauses count once, as Lucene keeps those occurs in sets.
  - The SHOULD rule for a query with `must` or `filter` and no `minimum_should_match` is ported.
- **Other clauses:**
  - `ConstantScore` visits its query under FILTER.
  - `Boost` is transparent.
  - `DisjunctionMax` gives one SHOULD sub-visitor a disjunct.
  - A `function_score` recurses, verified without `min_score` and unverified with it. `boosting` builds Lucene's function score query, unverified as in Java. `script_score` builds OpenSearch's, so it is verified without `min_score` where Java's `ScriptScoreQuery` is not; it matches exactly its query, so this is sound.
- **Terms:**
  - `Term`, `TermInSet`, synonym, blended term, span term and span or give terms, verified.
  - A phrase gives its terms under a MUST sub-visitor, unverified.
  - A multi-phrase is a MUST sub-visitor with one SHOULD sub-visitor a position.
- **Leaves:**
  - `MatchAllDocs` gives match-all and `MatchNoDocs` gives match-none.
  - A point or range clause is `UNKNOWN`. A conjunction drops an `UNKNOWN`, so `tag AND price range` still narrows on `tag`.
  - Span near, first, not, containing, within and field masking give their terms under a MUST sub-visitor, unverified, as Lucene's `visit` does.
  - Every other clause is `UNKNOWN`, including nested, multi-term and payload spans, intervals, common terms and `IndexOrDocValues`.
- **A build that can change later is `UNKNOWN` as a whole.** The build records it in the query context (`QueryContext::volatile`) when it reads `now` or a field that an extension analyses. Java gives a `now` range beside a term the term, unverified; the port's whole-query `UNKNOWN` is broader. Part D's field mode records a field the mapping lacks, mapped as text under the setting; until D lands, an unmapped `term` builds `match_none` and is analysed as such, so part C must not land before D. Lookups Java resolves leniently do reach the analysis, as in Java: `exists` and `intervals` on an unmapped field build `match_none`, and field patterns resolve against today's mapping. Part D decides whether those mark the build. Such a query builds differently at search time: a `match_none` from no tokens, from an inverted date range or from a field mapped later, or a text build of a field later mapped as `keyword`, could match differently.
- **Java's arithmetic.** `handleConjunction`, `handleDisjunction` and `Result` are ported with Java's `minimum_should_match` arithmetic. Where Java would throw (msm above the extraction count, or an empty clause list), the port gives `UNKNOWN`, never a panic.
- `selectBestResult` is not ported. It serves only indexes created before 6.1.

### B. The candidate query on the reader

This is in `crates/reader/src/percolate.rs`. It is sound over today's data, where every stored query is `failed`.

- **The terms.** After the in-memory segment is built, its terms are listed as `field\0term`, over every field, in `TermsEnum` order. The list's bytes are reserved first, from the segment's term count and bytes, and so are the clauses built from it.
- **The query, per segment of the percolator index:**
  - If the terms plus one fit in the max clause count, a `CoveringQuery` with one `TermQuery` per term on `<field>.extracted_terms`, whose minimum is the numeric doc value `<field>.minimum_should_match_field`, ORed with `extraction_result:failed`.
  - Otherwise a `TermInSetQuery` over the terms, ORed with `failed`.
  - A segment whose field infos hold `<field>.range_field`, written by a Java writer, takes every live document as a candidate. No range query is built, so a range extraction Java counted in the minimum cannot drop a match.
- **Verification** is unchanged from slice 1. The shortcut for `complete` matches is slice 3.

### C. The writer indexes the extraction

This spans `oss-doc`, `oss-writer` and `oss-node`. `PercolatorAnalyzer::analyze` returns the extraction.

- **`UNKNOWN`:** only `failed` in `<field>.extraction_result`, as slice 1 writes.
- **Otherwise:**
  - Each term goes in `<field>.extracted_terms` as `f\0term`: a keyword, docs only, no norms, no doc values.
  - `extraction_result` is `complete` when verified and `partial` when not. A match-all result writes `failed`, plus `complete` when verified.
  - `<field>.minimum_should_match_field` gets the result's msm as a NUMERIC doc value, as Java's `NumericDocValuesField`.
  - `_field_names` gets the percolator field.
- **Replay and the overlay never refuse.**
  - On a node with an analyser, a replay runs the extraction. An analysis error indexes `failed`.
  - A replay on a node without one, and the reader's overlay, index `failed`.
  - A stored query in writes not yet flushed is therefore a candidate of every percolate.

### D. Unmapped fields and stored scripts

The checks run at index time and when a stored query is verified.

- **The setting.** `index.percolator.map_unmapped_fields_as_text` is an index setting with Java's name and default (false). It is not dynamic, as Java's index-scoped setting is not.
- **The query context gains a field mode.**
  - At index time a field the mapping lacks is refused with Java's message, `No field mapping can be found for the field with name [<f>]`. With the setting on, it is analysed as `text` with the standard analyzer instead.
  - When a stored query is verified, the setting maps the field as text the same way; the in-memory segment indexes the documents with the index mapping and its dynamic rules, as Java's mapper does. With the setting off, verification stays lenient, so stored queries an earlier slice accepted still verify, matching nothing on that field.
- **Exceptions.** The lookups Java resolves without failing stay lenient: `exists`, and field patterns.
- **Stored scripts.** A stored script named by `id` is refused at index time, on the parsed query, wherever it appears: the `script` query, `script_score`, `function_score` script functions, and the `terms_set` msm script.
- `PercolatorAnalyzer::analyze` takes the index settings, so the writer sees the setting. ADR 0112's amendment is corrected: the refusal is a field mode of the builder, not a walk of the built query.

## Acceptance criteria

- AC-1: (part A)
  - The analyser gives Java's result for every case of `QueryAnalyzerTests` (3.10.0) over a clause the reader builds: the extractions, `verified`, msm and `matchAllDocs`. Each case left out is named in the test file with its reason.
  - A query built with `now` or over an extension-analysed field (including `intervals` and `more_like_this` beside a term) is `UNKNOWN`.
  - A span near beside a verified filter, and inside a `dis_max`, stays unverified. `boosting` is unverified.
  - The Java cases over points and ranges (`testPointRangeQuery*`, `testIndexOrDocValuesQuery`, `testRangeAndTermWithNestedMSM`, `testCombinedRangeAndTermWithMinimumShouldMatch`) and over block joins are among those named, with the reason that this port treats them as `UNKNOWN`.
  - Duplicate `filter` clauses stay verified. A `must_not` visited with a `should` unverifies.
  - No input panics.
- AC-2: (part A) stored queries as JSON, parsed and built by the reader, give the result `QueryAnalyzer` gives the query OpenSearch 3.10's `toQuery` builds for the same JSON, read from both sources. A recording from the Java jars replaces the reading when they can be run here. They cover `term`, `terms`, `match` (one word and two, `and`), `match_phrase`, `bool` with every occur and `minimum_should_match`, `dis_max`, `constant_score`, `function_score`, `span_term`, `span_or` and `match_all`. A range and `nested` give `UNKNOWN`, the stated difference, and their fixtures record Java's result beside it.
- AC-3: (part B) a percolate returns the same matches as verifying every stored query, over a fixed set and over a seeded random duel (stored queries × documents, as Java's `CandidateQueryTests.testDuel`).
  - The fixed set includes a document of 1,023 and of 1,024 distinct terms, an empty document, a `documents` array whose match is in the second document, nested documents, and stored queries with only `failed`.
  - A Java-written segment with `range_field` keeps its range queries as candidates.
- AC-4: (part B) a cold percolate's requests and round trips at 1 document term and at 1,023 are `exact` rows of `docs/request-budgets.md`, enforced by `crates/node/tests/percolate.rs`. The candidate list's bytes are reserved before allocation. A reservation one byte short is refused.
- AC-5: (part C) a stored query is indexed with Java's fields:
  - a term: `f\0v`, `complete`, msm 1;
  - two terms under `must`: both, `complete`, msm 2;
  - a phrase: `partial`;
  - match_all: `failed` and `complete`, msm 0;
  - match_none: `complete`, no terms, msm 0;
  - an unknown query: only `failed`.

  The msm field is NUMERIC. `_field_names` holds the field whenever the result is not `UNKNOWN`. A replay on a node with an analyser indexes the same fields. A replay whose analysis fails, one without an analyser, and the overlay index `failed`.
- AC-6: (part C) end to end, a stored query whose terms the documents lack is not verified. It sits in a segment of its own, whose stored fields the meter shows untouched. Matches equal AC-3's oracle.
- AC-7: (part D) a stored query over an unmapped field is refused with Java's message, and one built over it under the setting is `UNKNOWN` to the analyser. With the setting on it is accepted and matches as text at search time. `exists` on an unmapped field is accepted. A stored query accepted under the setting, whose field a later document maps as `keyword`, still matches. A stored script by `id` is refused in each of the four places. Slice 1's `{"term":{"missing":"x"}}` acceptance test now asserts the refusal.

## Test plan

- Tests by part:
  - A: `crates/reader/src/percolate_analyze/tests*.rs`.
  - B: `crates/reader/src/percolate_tests.rs` and `crates/node/tests/percolate.rs`.
  - C: `crates/doc/tests/percolator.rs`, `crates/writer/tests/it/shard_percolator.rs` and `crates/node/src/writer/percolator_check_tests.rs`.
  - D: `percolator_check_tests.rs` and `crates/node/tests/percolator.rs`.
- Each test fails first. Planted faults:
  - disjunction msm summed over all clauses;
  - `must_not` visited before `should`;
  - `filter` not deduplicated;
  - the `now` guard off;
  - the pin guard off;
  - the unmapped and as-text guards off;
  - the covering minimum ignored;
  - `failed` dropped from the covering branch, and separately from the fallback;
  - the `range_field` fallback off;
  - a replay refusing on an analysis error;
  - the msm doc value written as SORTED_NUMERIC.

## S3 request budget

- **Index time:** none added. The postings and doc values go into the segment blob the document is already in.
- **Search:** per segment, the postings of the document's terms in `extracted_terms`, the msm doc values, and the candidates' stored fields. AC-4 holds the exact numbers. If the postings come one term per round trip, they are prefetched together, as the stored fields are.
- **Idle:** 0.

## Switch

Decided before part C merges, from a provisional measurement: a percolate at 10 and at 100,000 stored queries, against verifying every stored query. If the covering query costs more than verifying at small counts, a cluster default picks verify-all below a stored-query count, as the switch rule requires.

## Risks

- **Memory.** The candidate list and up to 1,023 sub-scorers a segment are reserved after the in-memory segment is built, from its term bytes.
- **Correctness.** A narrowing bug loses matches silently. AC-3's duel and the fixed set compare with verify-all. AC-2 compares with Java's extraction.
- **CPU.** lucene-rust's `CoveringScorer` checks every sub-scorer at each step. The measurement under Switch covers it.

Differs from OpenSearch:

- Ranges are not extracted. A range is `UNKNOWN`, so it narrows only through the clauses beside it. Java extracts it into `range_field`.
- Nested, intervals, common terms and `IndexOrDocValues` are `UNKNOWN`. Java recurses into some of them.
- A verified sibling never re-verifies an unverified one, where Java's overwrite does.
- `script_score` without `min_score` is verified.
- A `now` range makes the whole query `UNKNOWN`.
- Clauses within one occur are walked in the order written; Lucene walks its hash sets and multisets in hash order. Where repeated terms make `handleConjunction`'s msm depend on order, both values are sound and Java's varies between JVM runs, so no test asserts one.
- `query_builder_field` is still not written (ADR 0112).
