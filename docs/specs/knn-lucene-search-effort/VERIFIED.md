# Verification

- AC-1: `lucene_effort_improves_recall_without_widening_the_answer` checks
  the Rust graph regression. The stock fixture checks OpenSearch 3.10.0 with k-NN
  3.10.0.0 on 1,024 deterministic input rows with every fifth vector
  omitted. The stock replay found target 8 with effort 1,024 at score 1.0
  and returned document 348 with effort 1. Both queries returned one hit.
  An invalid dimension returned 400. Reproduce with
  `python3 fixtures/stock-plugins/knn_lucene_effort.py PORT` against the
  local stock node. The Rust graph regression failed without the wider beam.
- AC-2: `options_the_lucene_engine_accepts_leave_the_answer_unchanged` and
  `a_parameter_the_combination_lacks_is_a_query_shard_failure` cover
  query behavior and radial validation.
- AC-3: `inline_vector_refusals_precede_warming_and_valid_filters_still_search`
  checked request admission with 2,240
  bytes reserved for effort 3 and 85,184 for effort 128, and refused
  undersized request budgets. Measured peak heap after admission on warm
  search was 7,014,249 and 7,013,745 bytes respectively. The guarded paths
  include the initial scroll count, internal shard calls and retained
  nested expansions.
- AC-4: `inline_vector_refusals_precede_warming_and_valid_filters_still_search`
  used kernel demand paging and the S3 emulator. Each effort used two
  GETs and 13 Range GETs for 134,196 bytes cold, then zero operations and
  bytes warm. A 96 KiB pager budget returned 429 after the lexical shard
  open with no change to the S3 meter or ANN execution counter.
- AC-5: `knn_index_effort_round_trips_and_null_clears_it` accepted zero-padded
  values and cleared the stored setting on null. The live HTTP fixture
  measured implicit effort 128 giving the
  same hits and reservation as an explicit 128 on the opened shard, with
  zero warm S3 requests. Explicit effort 3 used the narrow reservation
  without consulting the live source. On serverless main `884d0162`,
  `a_reopened_scroll_keeps_the_effort_used_to_count_its_hits`,
  `a_new_scroll_id_carries_an_effort_even_when_the_setting_was_unset`,
  and `the_index_effort_is_a_dynamic_positive_signed_integer` passed.
  The eleven URI-query regressions and the inline vector validation also passed.
- AC-6: `knn_effort_reuses_confirmations_and_observes_updates_and_resets`
  observed an update and reset after the confirmation window. It checks the
  metered confirmation and cached-setting path.
- Stock index effort replay. For target 3, a query with no explicit effort
  returned document 821 after setting the index effort to 2, then target 3
  with score 1 after updating to 1,024. Explicit effort 1 still returned
  821 with the index set to 1,024. Before either update, omitting effort
  matched explicit effort 100. Invalid dimensions returned 400.

On serverless main `bb3e5822` with the paired Disk HNSW and pager changes,
the Linux HTTP fixture passed again. Both search efforts read 134,196 bytes
in two GETs and 13 Range GETs cold. Both warm repeats transferred zero
bytes in zero requests. A hybrid vector explain with an explicit widened
effort returned 501 under a tight reservation budget and left both the
S3 meter and ANN query counters unchanged. Five scroll tests passed,
including the version-1 continuation and version-2 setting capture checks.
