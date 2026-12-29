# Percolator: the verification shortcut

## Serves

Slice 3 of [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md). It follows [query-percolate-extract](../query-percolate-extract/SPEC.md). Invariants: I-13 (REST matches OpenSearch), ADR 0004 (bounded memory), and the S3 cost rules.

## Change

Java skips the `MemoryIndex` verification of a candidate that the index marked `complete` (`PercolatorFieldMapper.percolateQuery`, `PercolateQuery.createWeight`, modules/percolator, OpenSearch 3.10.0). Its conditions:

- The percolate has no scores to compute: its weight is created with `COMPLETE_NO_SCORES`.
- One document is percolated, with no nested documents: the in-memory index's `maxDoc` is 1.
- The covering query's minimum is in use (`canUseMinimumShouldMatchField`).

A candidate that also holds `<field>.extraction_result:complete` then matches without its stored query being read.

The port, in `crates/search/src/percolate.rs` and `percolate_candidates.rs`:

- **Where there are no scores.** A percolate node is unscored when it is reached through a `bool`'s `filter` or `must_not`, or a `constant_score`'s filter, at any depth. `must`, `should`, `dis_max`, `function_score`'s query, `nested` and a name keep the parent's mode, except that with `include_named_queries_score` a named query is scored, as `MatchedQueriesPhase` scores each named query on its own. The search's root counts as scored, and so is every hybrid sub-query. Java also drops scores for a search sorted without `_score`. The port verifies there, which costs reads, never matches.
- **One document.** The in-memory segment holds exactly one document.
- **The minimum.** The port always counts against the minimum, at any number of terms (query-percolate-extract part B). So the shortcut applies to a segment whose candidates come from the count, and to a segment whose candidates are `failed` alone. It does not apply to a segment holding a Java `range_field`, whose candidates are every live stored query.
- **`complete`** is looked up with the first batch of document terms. Its dictionary block and its posting list's first page are announced with that batch, so it adds no round trip while its postings fit a page.
- **A verified candidate** matches with score 0, as Java's no-score scorer gives. Its stored fields are neither prefetched nor read. The remaining candidates are prefetched and verified as before.
- **Memory.** The candidates are split into two lists, verified and to verify, together as long as the one list was. No reservation changes.

## Acceptance criteria

- AC-1: a percolate under a `bool` `filter`, under `must_not` and under `constant_score`, of one document, gives the same hits as the same percolate under `must`, over stored queries that are `complete`, `partial`, `failed` with `complete` (match_all), and `failed`, in segments of each kind (counted, `failed` alone).
- AC-2: the shortcut is off for a scored percolate, for one under a name when `include_named_queries_score` is set (the named score equals the scored percolate's), for two documents, for one document with a nested object, and for a segment with a Java `range_field`. With the shortcut planted on in each of those cases, a test turns red.
- AC-3: a cold percolate of one term in a `bool` filter, whose only candidate is `complete`, sends 1 request in 1 round trip, an `exact` row of `docs/request-budgets.md`. The scored rows of query-percolate-extract AC-4 stay at 2.
- AC-4: a cold percolate in a `bool` filter whose only candidate is `partial` costs no more requests and round trips than the same percolate scored, an `exact` row.

## Test plan

- Reader unit tests in `crates/search/src/percolate_candidates_tests.rs` for the split, and in `crates/search/src/percolate_tests.rs` for the context walk.
- End-to-end in `crates/node/tests/it/percolate.rs` for AC-1 and AC-2, written by the Rust writer.
- `crates/node/tests/it/percolate_budget.rs` for AC-3 and AC-4.

## S3 request budget

- **Index time:** none.
- **Search:** fewer. A verified candidate's stored fields are not read. When every candidate is verified, the stored-field round is gone. `complete`'s postings ride the first batch's round. A posting list of `complete` longer than a page (above about a million stored queries a segment) adds one round, as any long posting list does.
- **Idle:** 0.

## Switch

No setting. AC-4 holds: a filtered percolate whose candidate must be verified costs the same 2 requests in 2 round trips as the scored one, so the shortcut costs nothing it does not save, and Java always applies it.

## Risks

- A writer that marks a query `complete` that is not would make the shortcut return a false match. Java has the same exposure; the extraction is held by query-percolate-extract AC-1, AC-2 and AC-5.
