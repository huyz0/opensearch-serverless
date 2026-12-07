# Hybrid explain

## Serves

`explain` on a `hybrid` search, one of the hybrid-search gaps after [hybrid-query](../hybrid-query/SPEC.md) and [hybrid-collapse](../hybrid-collapse/SPEC.md).

## Change

An `explain` was refused with 501. As in stock 3.10.0, each hit carries an `_explanation` of "combined score of:" whose details are the explanations of every sub-query for that document, in order, a sub-query that does not match it explained as Lucene says ("no matching term", "Failure to meet condition(s) of required/prohibited clause(s)"). The root's value is the best of the details' values: the raw score, not the fused one in `_score`. The shard builds the explanations once over the hits it kept, after the sub-queries have run (a sub-query's own pass does not explain), so the cost is one explanation a sub-query for each kept hit, at most five times the pagination depth; with no `explain` nothing changes. Only the page is written but every kept hit is explained, because the coordinator picks the page after fusion; explaining at render time would bound the cost by the page and is a follow-up. The search reserves 4 KiB for each explained (hit, sub-query), an estimate and not a measurement. A sub-query this node cannot explain is refused before any pass runs, whether or not a hit would follow. Over the kept hits the segments are those the search already read: the request count of a cold explained search equals the plain one's (`an_explain_adds_no_object_store_request_to_a_cold_hybrid_search`). The fixture is recorded from stock 3.10.0 (`hybrid-explain-one-shard`).

With `explain` on, stock's normalised `_score` differs from its own plain one in the fourth digit (the same query gave 0.40323433 plain and 0.40313748 explained); this node scores as plain, and the fixture normalises `_score` for that reason alone, the order being compared. Still refused (501, by name) with a hybrid query: an explain over a `knn` or `percolate` sub-query, and over the queries a search's explain does not give as stock does (a range or other points query, `exists`, `ids`, a boosted `constant_score`, and so a `function_score`).

## Acceptance criteria

- AC-1: each hit carries "combined score of:" with one detail a sub-query, the root's value the best of them, and no hit is explained without `explain`.
- AC-2: an explain over a sub-query this node cannot explain as stock does is refused by name with 501.
- AC-3: an `explain` adds no object-store request to a cold search.
- AC-4: A hybrid explain with a reachable k-NN sub-query returns the existing
  typed 501 before ANN preparation. When vectors are still cold on an open
  shard, the refusal changes neither k-NN counters nor metered operations or
  bytes. A subsequent valid query can still warm and search those vectors.
  The refusal can precede vector mapping errors for a parsed query, such
  as a vector whose dimension does not match the field.
