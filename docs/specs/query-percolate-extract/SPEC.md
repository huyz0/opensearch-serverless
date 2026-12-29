# Percolator: extracted terms and the candidate query

## Serves

Slice 2 of [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md), and the amendment's unmapped-field refusal. It follows [query-percolate](../query-percolate/SPEC.md). Invariants: I-13 (REST matches OpenSearch), ADR 0004 (bounded memory), and the S3 cost rules.

## Change

Four parts land in the order A, B, D, C, one PR each. The order matters. A reader that takes only `failed` as candidates misses every stored query a narrowing writer marks `complete` or `partial`, so the candidate query (part B) ships before the writer writes the new fields (part C). The strict field mode (part D) ships before C, so no stored query C narrows was built over a field the mapping lacks.

### A. The `QueryAnalyzer` port

It lives in `crates/search/src/percolate_analyze/` and is pure code; nothing is wired to it yet. It is ported from `QueryAnalyzer` (modules/percolator) at 3.10.0.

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
- **A build that can change later is `UNKNOWN` as a whole.** The build records it in the query context (`QueryContext::volatile`) when it reads `now` or a field that an extension analyses. Java gives a `now` range beside a term the term, unverified; the port's whole-query `UNKNOWN` is broader. Part D's field mode records a field the mapping lacks, mapped as text under the setting; until D lands, an unmapped `term` builds `match_none` and is analysed as such, so part C must not land before D. Field patterns, which Java resolves leniently, resolve against today's mapping and do not mark the build: Java extracts them the same way. An `exists` read as text builds `match_none` and marks the build. Such a query builds differently at search time: a `match_none` from no tokens, from an inverted date range or from a field mapped later, or a text build of a field later mapped as `keyword`, could match differently.
- **Java's arithmetic.** `handleConjunction`, `handleDisjunction` and `Result` are ported with Java's `minimum_should_match` arithmetic. Where Java would throw (msm above the extraction count, or an empty clause list), the port gives `UNKNOWN`, never a panic.
- `selectBestResult` is not ported. It serves only indexes created before 6.1.

### B. The candidate query on the reader

This is in `crates/search/src/percolate.rs`. It is sound over today's data, where every stored query is `failed`.

- **The terms.** After the in-memory segment is built, its terms are walked as `field\0term`, over every field (nested documents included), in `TermsEnum` order. They are streamed into one reused key buffer, never listed.
- **The candidates, per segment of the percolator index,** are what Java's candidate query matches. That query is a `CoveringQuery` with one `TermQuery` per document term on `<field>.extracted_terms`, whose minimum is the numeric doc value `<field>.minimum_should_match_field`, ORed with `extraction_result:failed`:
  - Each document term's postings in `<field>.extracted_terms` add one to a per-document count. A document is a candidate when its count reaches its minimum (at least 1; a document without one never does, as `CoveringScorer` treats a missing value), or when it holds `failed`. The minimum is read as NUMERIC, or as a single-valued SORTED_NUMERIC.
  - This gives the covering query's matches without building it, so no fallback is needed above the max clause count. Java falls back to a `TermInSetQuery` there, which drops the minimum. The port's count keeps it, which is narrower and still sound. The counts take 4 bytes per document of the segment, reserved with the rest of a stored query's bytes before the search.
  - A segment without `<field>.extracted_terms` takes the postings of `failed` alone, with no counts.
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
- **Where the mode applies.** Every builder that resolves one named field through `QueryShardContext.fieldMapper` or `getFieldType` in Java: the term-level and full-text queries (through the reader's `field_type`), `multi_match` names that are not patterns (`cross_fields` included), `span_term`, `field_masking_span`'s field, `span_gap`, `intervals` (its field and every `use_field`), `combined_fields`, `common`, `more_like_this`, `rank_feature`, `distance_feature`, the `terms_set` msm field, function score decay fields, and the geo queries and radial `knn`, whose `ignore_unmapped` Java reads only after `fieldMapper`. `exists` on a single name that is no object reads `fieldMapper` too (`getMappedField`, run by the rewrite on the strict context), so it is refused; read as text it builds `match_none`, as `newFieldExistsQuery` does. Under the setting each builder then applies its own type check to the text field, as Java's does. `field_value_factor` and `random_score` read the mapper service directly in Java and keep their own handling. Metadata fields (`_id`, `_index`, `_routing`, `_seq_no` and the rest Java registers) are resolved by Java's mapper service without a mapping and are never refused or read as text.
- **Exceptions.** The lookups Java resolves without failing stay lenient: field patterns and object paths, in `exists`, `multi_match` and the query string queries.
- **Stored scripts.** A stored script named by `id` is refused at index time wherever it appears: the `script` query, `script_score`, `function_score` script functions, and the `terms_set` msm script. The check reads the stored query's recorded JSON tokens before the parse, because the reader resolves a stored script while parsing: an object under `script` inside a `script` or `script_score` object, or under `minimum_should_match_script`, that has an `id`. The refusal is `illegal_argument_exception`, a documented difference (ADR 0112): Java stores the rewritten query.
- **How the writer sees the setting.** A create checks it (`true` or `false`, Java's strict boolean) and stores it in the descriptor; it is static, as in Java. The writer reads it once when it opens a shard and builds that shard's check with it, so `PercolatorAnalyzer::analyze` keeps its signature. ADR 0112's amendment is corrected: the refusal is a field mode of the builder (`QueryContext::unmapped`), not a walk of the built query.

## Acceptance criteria

- AC-1: (part A)
  - The analyser gives Java's result for every case of `QueryAnalyzerTests` (3.10.0) over a clause the reader builds: the extractions, `verified`, msm and `matchAllDocs`. Each case left out is named in the test file with its reason.
  - A query built with `now` or over an extension-analysed field (including `intervals` and `more_like_this` beside a term) is `UNKNOWN`.
  - A span near beside a verified filter, and inside a `dis_max`, stays unverified. `boosting` is unverified.
  - The Java cases over points and ranges (`testPointRangeQuery*`, `testIndexOrDocValuesQuery`, `testRangeAndTermWithNestedMSM`, `testCombinedRangeAndTermWithMinimumShouldMatch`) and over block joins are among those named, with the reason that this port treats them as `UNKNOWN`.
  - Duplicate `filter` clauses stay verified. A `must_not` visited with a `should` unverifies.
  - No input panics.
- AC-2: (part A) stored queries as JSON, parsed and built by the reader, give the result `QueryAnalyzer` gives the query OpenSearch 3.10's `toQuery` builds for the same JSON, read from both sources. A recording from the Java jars replaces the reading when they can be run here. They cover `term`, `terms`, `match` (one word and two, `and`), `match_phrase`, `bool` with every occur and `minimum_should_match`, `dis_max`, `constant_score`, `function_score`, `span_term`, `span_or` and `match_all`. A range and `nested` give `UNKNOWN`, the stated difference, and their fixtures record Java's result beside it.
- AC-3: (part B) a percolate returns the same matches as verifying every stored query: every stored query that matches a document is a candidate.
  - This holds over a seeded random duel (stored queries × documents, as Java's `CandidateQueryTests.testDuel`). Each stored query's fields are written from part A's analysis, as part C will write them, and the duel also shows that some stored queries are narrowed away.
  - The fixed set includes a document of 1,023 and of 1,024 distinct terms, terms split over batches by bytes, an empty document, a `documents` array whose match is in the second document, nested documents, a minimum reached only across fields, deleted stored queries, and stored queries with only `failed`.
  - A segment with `range_field` keeps every live document as a candidate.
- AC-4: (part B, checked once part C writes the fields) a cold percolate's requests and round trips at 1 document term and at 1,023 are `exact` rows of `docs/request-budgets.md`, enforced by `crates/node/tests/it/percolate_budget.rs`, over a stored segment whose `extracted_terms` spans several pages. The counts and the term batch are reserved before allocation. A reservation one byte short is refused.
- AC-5: (part C) a stored query is indexed with Java's fields:
  - a term: `f\0v`, `complete`, msm 1;
  - two terms under `must`: both, `complete`, msm 2;
  - a phrase: `partial`;
  - match_all: `failed` and `complete`, msm 0;
  - match_none: `complete`, no terms, msm 0;
  - an unknown query: only `failed`.

  The msm field is NUMERIC. `_field_names` holds the field whenever the result is not `UNKNOWN`. A replay on a node with an analyser indexes the same fields. A replay whose analysis fails, one without an analyser, and the overlay index `failed`.
- AC-6: (part C) end to end, a stored query whose terms the documents lack is not verified. It sits in a segment of its own, whose stored fields the meter shows untouched. Matches equal AC-3's oracle.
- AC-7: (part D) a stored query over an unmapped field is refused with Java's message, and one built over it under the setting is `UNKNOWN` to the analyser. With the setting on it is accepted and matches as text at search time. `exists` on an unmapped field is refused, and a field pattern is accepted; a metadata field is never refused. A stored query accepted under the setting, whose field a later document maps as `keyword`, still matches. A stored script by `id` is refused in each of the four places. Slice 1's `{"term":{"missing":"x"}}` acceptance test now asserts the refusal.

## Test plan

- Tests by part:
  - A: `crates/search/src/percolate_analyze/tests*.rs`.
  - B: `crates/search/src/percolate_candidates_tests.rs`, `percolate_duel_tests.rs` and, with part C, `crates/node/tests/it/percolate.rs`.
  - C: `crates/doc/tests/it/percolator.rs`, `crates/shard-engine/tests/it/shard_percolator.rs` and `crates/node/src/writer/percolator_check_tests.rs`.
  - D: `percolator_check_tests.rs` and `crates/node/tests/it/percolator.rs`.
- Each test fails first. Planted faults:
  - disjunction msm summed over all clauses;
  - `must_not` visited before `should`;
  - `filter` not deduplicated;
  - the `now` guard off;
  - the pin guard off;
  - the unmapped and as-text guards off;
  - the covering minimum ignored;
  - a missing minimum read as 0;
  - `failed` dropped from the candidates;
  - the `range_field` fallback off;
  - a replay refusing on an analysis error;
  - the msm doc value written as SORTED_NUMERIC.

## S3 request budget

- **Index time:** none added. The postings and doc values go into the segment blob the document is already in.
- **Search:** the postings of the document's terms in `extracted_terms`, the msm doc values, and the candidates' stored fields. The document's terms are looked up in batches of at most 1,024 terms or 64 KiB, each batch across every segment. A batch's dictionary blocks and each posting list's first page are announced together (`prefetch_query`), so a cold batch waits two round trips however many terms and segments it has, plus one a later page of a posting list longer than a page. The minimums' doc values are announced once, a round before the first batch: 1 + 2 × batches rounds for short postings. The open already reads a file of at most a page, the minimums' included, and a posting list of one document comes inside its dictionary block, so a batch of such terms waits one round and the candidates' stored fields one more: AC-4 measures 2 requests in 2 rounds at 1 and at 1,023 document terms, over 20,000 stored queries in two segments. A posting list longer than a page adds a round; AC-4 does not measure that case, which needs a stored term shared by hundreds of thousands of queries. The batch's bytes are reserved with the search. AC-4 holds the exact numbers once part C writes the fields.
- **Idle:** 0.

## Switch

Decided before part C merges, from a provisional measurement: a percolate at 10 and at 100,000 stored queries, against verifying every stored query. If the covering query costs more than verifying at small counts, a cluster default picks verify-all below a stored-query count, as the switch rule requires.

**Decision: no switch.** Provisional numbers: emulated store, release build, one shard on a node that took it over (2026-12-03). The stored queries were each a `bool` of a `term` and a two-word `match`, and the document matched one of them. Verify-all was a local change that made every live stored query a candidate.

**First search after the takeover**, over five fresh clusters per mode:

| Stored queries | Covering query | Verify-all |
|---|---|---|
| 10 | 1.73–2.08 ms, median 1.87 | 1.65–2.17 ms, median 1.79 |
| 10,000 | 3.6–10.1 ms | 108–117 ms |

**Steady state**, median of 41 searches, two runs:

| Stored queries | Covering query | Verify-all |
|---|---|---|
| 10 | 1.36–1.40 ms | 1.45–1.55 ms |
| 1,000 | 1.57–1.60 ms | 13.2–17.9 ms |
| 100,000 | 28–34 ms (three searches) | 1.05–1.39 s |

**Requests:** every first search above sent 0 requests in both modes.

- A small stored segment's files each fit a page, and a cold open reads every such file in its one merged read ([reader-open-prefetch](../reader-open-prefetch/SPEC.md)). At small counts the extracted terms, the minimums and the stored fields arrive together, so the covering query's extra rounds (1 + 2 × batches) occur only once those files outgrow a page.
- At that size, verify-all reads every page of the stored fields and runs every stored query, which already costs more than 100 ms at 10,000 queries.
- The covering query's own cold rounds over large segments are AC-4's rows.

**Conclusion:**
- At 10 stored queries the two modes cannot be told apart, cold or warm; the ranges overlap.
- From 1,000 queries up, the covering query is 8 to 35 times faster.
- No measured downside means no switch.

## Risks

- **Memory.** The counts are 4 bytes per stored query, and a batch at most 128 KiB of keys plus a clause a term, both reserved before the search.
- **Correctness.** A narrowing bug loses matches silently. AC-3's duel and the fixed set compare with verify-all. AC-2 compares with Java's extraction.
- **CPU.** One postings walk per document term per segment, with no scorer. The measurement under Switch covers it.

Differs from OpenSearch:

- Ranges are not extracted. A range is `UNKNOWN`, so it narrows only through the clauses beside it. Java extracts it into `range_field`.
- Nested, intervals, common terms and `IndexOrDocValues` are `UNKNOWN`. Java recurses into some of them.
- A verified sibling never re-verifies an unverified one, where Java's overwrite does.
- `script_score` without `min_score` is verified.
- A `now` range makes the whole query `UNKNOWN`.
- Clauses within one occur are walked in the order written; Lucene walks its hash sets and multisets in hash order. Where repeated terms make `handleConjunction`'s msm depend on order, both values are sound and Java's varies between JVM runs, so no test asserts one.
- Above the max clause count Java's candidate query is a `TermInSetQuery` that ignores the minimum; the port's count keeps it.
- `query_builder_field` is still not written (ADR 0112).
