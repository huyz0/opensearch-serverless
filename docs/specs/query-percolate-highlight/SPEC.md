# Percolator: highlighting the given documents

## Serves

Slice 5 of [ADR 0112](../../adr/0112-percolator-queries-are-analysed-at-index-time-through-an-injected-analyser.md), its second half. It follows [query-percolate-slots](../query-percolate-slots/SPEC.md). Invariants: I-13 (REST matches OpenSearch), ADR 0004 (bounded memory), and the S3 cost rules.

## Change

A search with a `percolate` query and `highlight` highlights, for each hit, every given document in the hit's `_percolator_document_slot` with the hit's stored query, as `PercolatorHighlightSubFetchPhase` (modules/percolator, OpenSearch 3.10.0) does:

- **Which documents:** those the hit's slot field lists, for each percolate that wrote one, in the order slots are found (must, filter, should; never `must_not`).
- **Names:** a field of one given document keeps its name, `<field>`; with several given documents it is `<slot>_<field>`. When the search holds several percolates, each name is prefixed `<name>_`, the query's `name` or, without one, its field.
- **Merge:** the document's fields join the hit's own highlight. A name already there takes the new fragments in its place, as `HashMap.put` does, and the whole map is written in `java.util.HashMap` order, as the hit's own highlight already is.
- **The query:** the hit's stored query, built again from the `_source` the response has read, with the context the verification built it in: the mapping, the standard analyser, the search's `now` and the index's unmapped-field rule. The highlight options are the search's.
- **When it is built:** while the hit is written. What can be known before the response starts is refused before it, with 400 `illegal_argument_exception`: an index that pins an analyser, a given document over 1,000,000 bytes, and a hit on the page whose stored query the highlighter cannot read (`intervals`, `combined_fields`), which the verification records as it builds each matched stored query. A stored query that no longer builds while the hit is written cuts the 200 response short where it is, as a `_source` over 1,000,000 bytes already does.
- **Memory:** the highlight plan's copy of the given documents is reserved with the search. Before a hit's documents are highlighted, its scratch is reserved once for every percolate that matched it: one stored query's tree, parse and build at a time (each bounded by the hit's source), the most any one document's highlighting holds, and every document's fragments of every percolate, kept to merge until the hit is written. The reservation grows to the largest hit and is held for the response. The verification's list of matches the highlighter cannot read is counted in each stored query's bytes.
- **Differs:** a `hybrid` query's hits, `top_hits` hits and collapse `inner_hits` carry no slots, so they get no percolated highlight. Java builds the stored query once in the fetch phase; here it is built a second time while the hit is written, a CPU cost of one parse and build a hit. Its context counts the given documents where the verification's counts their nested objects too; no highlighted query reads it. Two percolates of one name share one slot field, as in Java; a slot past a percolate's own documents is skipped where Java would fail.

## Acceptance criteria

- AC-1: a percolate of one document and `highlight` on its field gives each hit the field under its own name, highlighted with that hit's stored query.
- AC-2: a percolate of several documents names each matched slot's field `<slot>_<field>`; with several percolates each name is prefixed by its `name` or its field.
- AC-3: the document's field replaces the hit's own of the same name, and the hit's own fields under other names are kept.
- AC-4: AC-1 to AC-3 hold on one shard and through the coordinator over two shards.
- AC-5: on an index that pins an analyser, or with a given document over 1,000,000 bytes, the search is refused with 400 before the response starts; a document of exactly 1,000,000 bytes is highlighted.
- AC-6: a hit on the page whose stored query is an `intervals` query is refused with 400 before the response starts.
- AC-7: the highlight names are written in `java.util.HashMap` order, and a percolate under `must_not` is not counted.
- AC-8: the search reserves the plan's copy of the given documents, and a hit's scratch covers every percolate's kept fragments.

## Test plan

- `crates/node/tests/it/percolate_highlight.rs`: end to end, AC-1 to AC-4, AC-6 and AC-7, on a one-shard and a two-shard index.
- `crates/search/src/percolate_tests.rs`: the search's reservation, for AC-8.
- `crates/search/src/percolate_highlight_tests.rs`: the names, the refusals before the response for AC-5, and a hit's scratch for AC-8.

## S3 request budget

None: the given documents are in the request, the stored query is read from the `_source` the response has already read, and highlighting is in memory.

## Switch

None: Java always highlights the documents when the search asks for highlighting, and it costs no request.
