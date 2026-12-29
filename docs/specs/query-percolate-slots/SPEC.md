# Percolator: `_percolator_document_slot`

## Serves

Slice 5 of [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md), its first half: the matched slots. Highlighting the given documents is [query-percolate-highlight](../query-percolate-highlight/SPEC.md). It follows [query-percolate](../query-percolate/SPEC.md). Invariants: I-13 (REST matches OpenSearch), ADR 0004 (bounded memory), and the S3 cost rules.

## Change

Each hit a `percolate` query matches carries, under `fields`, the places in the request of the given documents its stored query matches, as `PercolatorMatchedSlotSubFetchPhase` (modules/percolator, OpenSearch 3.10.0) writes them:

- **Which percolates:** those `locatePercolatorQuery` finds with Lucene's `QueryVisitor`, which does not enter a `must_not`: a percolate there gives no field and is not counted. They are taken in `BooleanQuery.visit`'s order of occurs: must, filter, should.
- **The field's name** is `_percolator_document_slot` when the search holds one such percolate, and `_percolator_document_slot_<name>` when it holds several, `<name>` being the query's `name` or, without one, its field (`PercolateQueryBuilder.doToQuery`). Two of one name write one field: the later one takes the hits it matches, as `setDocumentField` replaces a hit's field.
- **The slots** are ascending numbers from 0, one for each given document whose root the hit's stored query matches. Nested objects of a given document do not count: a slot is a root's place, found as Java finds it (`buildRootDocsSlots`).
- **Which hits:** those the percolate matched, taken from its matches. Java reruns every hit's stored query and drops the field when nothing matches; the matches hold exactly the hits that rerun would keep, so the hits are the same.
- **One given document:** every hit it matched has slot 0, and nothing runs again.
- **Several:** each hit's stored query runs again over the given documents, as Java's fetch phase runs it, and its matches are kept. The in-memory segment the verification built is kept for it, within the reservation it already holds, so the documents are not indexed again. The hits' stored fields are asked for together, a segment at a time: the candidates' verification has usually just read them, and otherwise they take one round, not one a hit.
- **Memory:** the slots of the hits are reserved with the search: for each percolate query, the hits the window can hold (at most the shard's documents) times an entry, its place in the list of matched hits, and 4 bytes a given document. The rerun's short-lived lists of matched given documents are bounded by the given documents, which the kept segment's reservation covers many times over.
- **Differs:** a `hybrid` query's hits, `top_hits` hits and collapse `inner_hits` carry no slots. The default name is the request's field, where Java takes the resolved field's name, which differs only through a field alias.

## Acceptance criteria

- AC-1: a percolate of one document gives each hit it matched `_percolator_document_slot: [0]`; with several percolates, each field carries its `name`, or its field without one, and a hit only another clause matched carries none; a percolate under `must_not` is not counted; two of one name write one field a hit.
- AC-2: a percolate of several documents gives each hit the ascending slots of the documents its stored query matches, counted over roots when a document has nested objects, over every segment and on a later page.
- AC-3: the slots cost no request: a cold percolate of three documents sends as many requests in as many round trips as the candidates' verification alone. The search reserves the slots' bytes.
- AC-4: a hit's slots and the fields API's values share one `fields` object, as `SearchHit` writes its document fields.

## Test plan

- `crates/node/tests/it/percolate_slots.rs`: end to end, for AC-1 and AC-2.
- `crates/node/tests/it/percolate_highlight.rs`: one `fields` object with the fields API, for AC-4.
- `crates/node/tests/it/percolate_budget.rs`: the request rows `percolate.cold.slots.*`, for AC-3.
- `crates/search/src/percolate_tests.rs` and `crates/search/src/percolate_slots_tests.rs`: the reservation, the field's name and how it is written.

## S3 request budget

- **Search:** none beyond the verification's while the hits' stored fields are still cached from it. `percolate.cold.slots.*` holds it at 2 requests in 2 round trips. Evicted, they are asked for in one batched round, as the response's own read of the hits would.
- **Index time and idle:** none.

## Switch

None: Java always writes the field, and it costs no request; its CPU is one in-memory search for each hit of a percolate of several documents.
