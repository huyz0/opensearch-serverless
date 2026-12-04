# Verification

- AC-1: `inline_vector_refusals_precede_warming_and_valid_filters_still_search`
  passed through REST on a fresh workspace build. It covers ten invalid
  radial-control placements plus dimension, L2 score and distance boundaries.
  Each refusal pins HTTP 400, the expected reason, every store-operation
  counter unchanged and zero additional fetched bytes after metadata/lexical
  open. The k-NN request counter also stays unchanged: no other vector clause
  runs first. Removing preflight was observed red on the bool case, with one
  executed vector clause against zero expected (`/tmp/knn-validation-red.log`).
- AC-2: `inline_vector_refusals_precede_warming_and_valid_filters_still_search`
  covers unprepared top-k in boosting, function
  filters and joins. Refusals preserve the existing error reason and happen
  without store requests or another executed vector clause. All 49 existing
  reader k-NN unit tests passed with normal test concurrency (0.13 s;
  `/tmp/knn-validation-reader.log`).
- AC-3: `inline_vector_refusals_precede_warming_and_valid_filters_still_search`
  accepts a valid radial filter inside a prepared top-k
  query and returns three hits. Ignored unmapped k-NN with an invalid but
  unexecuted filter, ignored nested paths (including an inner radial filter),
  and ignored missing child/parent relations return 200 with zero matches.
  Builder reachability is tracked separately from existing prepared top-k
  execution; the executor's existing visitor is unchanged.
- AC-4: `inline_vector_refusals_precede_warming_and_valid_filters_still_search`
  passed in 0.10 s
  (`/tmp/knn-validation-green-final.log`). On demand-paging hosts the test also
  requires a following valid search to read still-cold vector ranges. This
  local host refuses userfaultfd, so that physical cold-read assertion remains
  pending hosted qualification; local operation/byte/counter assertions ran.
  The walker adds no allocation or store call and uses the existing DSL depth
  bound. Reader/node all-target/all-feature clippy passed (50.01 s).

The same HTTP test also passed under `cargo nextest run -p oss-node
--all-features --test knn_validation` (one test, 0.111 s).

Scope is the main query tree, including hybrid narrowing. Separate post_filter,
rescore and aggregation-filter trees keep their existing validation timing and
remain on the delivery checklist. This record does not claim full gate, hosted
CI, merge or general control parity; those are still pending.
