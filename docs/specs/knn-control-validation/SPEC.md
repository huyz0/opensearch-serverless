# Validate vector queries before vector warming

An unsupported radial control can currently fail only after another k-NN
clause has warmed vector files. Validate the main executable query tree
before warming, keeping the existing supported prepared top-k placements.
Lucene HNSW effort is specified in
[search effort](../knn-lucene-search-effort/SPEC.md). Rescore application
remains separate.

## Acceptance criteria

- AC-1: radial mode, dimension, method and score-threshold refusals happen
  before further object-store requests, including inside a k-NN filter,
  either boosting branch, function filters, join queries and knn_score input.
- AC-2: top-k queries in placements that the executor does not prepare are
  explicitly refused before vector warming. Supported bool, constant_score,
  dis_max, function_score query and nested placements remain supported.
- AC-3: ignored unmapped k-NN nodes keep their existing no-match behavior;
  their unexecuted filters are not evaluated. Valid radial filters continue
  to work, including under a prepared top-k query and hybrid narrowing.
- AC-4: query traversal adds no store operations or request allocations;
  cold-refusal tests assert each metered operation unchanged. On demand-paging
  hosts, a subsequent valid query proves the vector pages were actually cold.

The recursive walk is bounded by the DSL's existing depth and clause limits.
The executor's supported placements and existing warm trigger are unchanged.
[ADR 0004](../../adr/0004-bounded-memory-and-streaming.md) and
[ADR 0014](../../adr/0014-open-indexes-pool.md) apply.

Separate post_filter, rescore and aggregation-filter query trees are outside
this prerequisite. Their existing builders still validate controls when they
run; moving those refusals ahead of main-query warming remains recorded work.
