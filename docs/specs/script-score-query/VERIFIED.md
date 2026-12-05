# The `script_score` query and `knn_score`: verified

Run 2026-11-30 in a Linux cloud sandbox (emulator store, so numbers are provisional).

- AC-1: `an_expression_script_replaces_the_query_score` in crates/reader/src/dsl/queries/script_score_query_tests.rs (the parse) and `an_expression_script_score_equals_function_score_that_replaces` in crates/reader/src/knn/engine_tests.rs (hit for hit over a real shard, with a boost)
- AC-2: `query_and_script_are_required_and_unknown_keys_refused` in crates/reader/src/dsl/queries/script_score_query_tests.rs (these messages follow `ScriptScoreQueryBuilder`'s and are not recorded from a stock node)
- AC-3: `a_knn_script_scores_every_document_with_a_vector_exactly` and `a_knn_script_scores_only_the_documents_the_query_matches` in crates/reader/src/knn/engine_tests.rs (equal to a brute-force scan)
- AC-4: `a_knn_script_outside_what_is_recorded_is_refused` in crates/reader/src/dsl/queries/script_score_query_tests.rs and `an_l2_script_over_a_field_in_another_space_is_refused` in crates/reader/src/knn/engine_tests.rs

The original recorded Faiss-create/script sequence is now NOT-RUN after its
create is explicitly refused. `the_stock_accepted_faiss_create_is_refused_without_running_dependent_searches`
in crates/compat/tests/node_cluster/knn_faiss_admission.rs asserts that refusal
against the unchanged stock recording. It does not count dependent script
observations as passes; the existing Reader exact-score tests above still pass.
