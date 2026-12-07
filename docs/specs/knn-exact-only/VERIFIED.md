# Verification

- AC-1: `an_index_without_knn_keeps_an_exact_only_vector_in_its_mapping`
  passed. `mapping_updates_on_an_exact_only_index_follow_the_stock_setting`
  replayed the stock create, mapping echo, and method/model update refusals.
  Stock also echoed `doc_values: true` when the create requested false.
- AC-2: `an_exact_only_vector_is_a_binary_doc_value_without_a_graph`
  verified the explicit document's big-endian values and field type.
  `a_reopened_exact_only_index_merges_binary_vectors_without_ann_files`
  wrote and reopened a shard and verified all values after merges.
  `exact_score_sees_unpublished_vectors_and_masks_committed_hits` passed
  on Linux with the merged engine pin. It scored a new vector and an
  update, masked a committed delete, and kept the published files
  unchanged after an overlay refresh. With the former refresh rule
  restored, the same test failed because the shard published a new commit.
  The HTTP S3 emulator trial reindexed all 1,536 vectors and verified the top hit after a restart.
- AC-3: `exact_only_vectors_replay_stock_float_scores_and_ann_refusal`
  matched the stock fixture through the HTTP S3 emulator on Windows and
  on Linux with query-owned local column leases.
  The test also excluded the closest document with a filter and
  scored a matching document without a vector at zero.
  `exact_scores_match_the_stock_float_space_formulas` passed for all
  five float spaces.
- AC-4: `exact_only_s3_requests_and_bytes` passed on the Windows
  HTTP S3 emulator with 1,536 32-dimensional vectors before local staging
  was introduced. The Linux Lucene-Rust fixture staged only the selected
  sparse column and its document index, across loose and compound segments
  with both doc-values layouts. Scoring and a warm repeat issued zero
  further object-store requests. Under a tight quota, a second column was
  refused while the first cursor was active and succeeded after that cursor
  closed. The old reader-lifetime reservation failed the second attempt.
  `an_unused_exact_scorer_leaves_its_column_unopened` passed on Linux.
  Creating a scorer succeeded for a variable-width binary column that the
  exact scorer cannot open. The column was rejected on its first scored
  document.
  The stock score and overlay HTTP tests passed with the merged
  Lucene-Rust revision `34ccc1c6347f4f93a57eb72cca0e70a6ea9c4a1e`.
  A separate run with that pin measured the following traffic in the
  Linux HTTP S3 emulator for 1,536 32-dimensional vectors.

  | Operation | GET | Range GET | PUT | LIST | DELETE | Bytes read | Bytes written |
  |---|---:|---:|---:|---:|---:|---:|---:|
  | Reindex | 104 | 2 | 1,556 | 8 | 1 | 429,567 | 1,302,420 |
  | Target refresh | 0 | 0 | 2 | 0 | 0 | 0 | 416,465 |
  | Cold lexical | 2 | 2 | 0 | 0 | 0 | 420,652 | 0 |
  | Cold exact | 2 | 2 | 0 | 0 | 0 | 420,652 | 0 |
  | Warm exact | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

  Both cold runs started a new node. No HEAD or COPY requests were recorded.
  `disk_tier_spills_files_only_where_the_engine_can_map_them` also passed on
  Windows and checks that opening a shard there reserves memory for its files.

The pre-change parser failed `an_index_without_knn_keeps_an_exact_only_vector_in_its_mapping`
when run against an existing pre-change `oss-doc` build. It reported
that an unset method was forbidden at `index.knn=false`.

All 19 tests passed in `cargo test --locked --offline -p oss-doc --test knn_document_memory --test knn_graph_spec --test knn_mapping`. The tests cover legacy mapping echoes, per-field format preservation and bounded memory for an oversized vector.
