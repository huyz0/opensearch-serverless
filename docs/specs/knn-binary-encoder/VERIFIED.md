# Verification

- AC-1: `new_binary_encoders_are_refused_even_with_stored_parse_options`
  was observed red with the new request check removed: the parser returned
  an accepted binary-labelled mapping. Restoring the guard passed all three
  new mapping tests, seven existing engine tests and the stock mapping
  fixture replay (`/tmp/knn-binary-red.log`, `knn-binary-doc-green.log`).
  `public_creates_updates_and_resolved_templates_refuse_the_binary_encoder`
  passed through the booted REST node: create and resolved component-template
  inheritance return 400 `mapper_parsing_exception`; mapping update returns
  501 `unsupported_mapping`. Failed creates leave no index. Explicit flat
  remains accepted. Definitions retain deferred validation at index creation.
- AC-2: `binary_dynamic_templates_cannot_create_unquantized_fields` passes
  direct and placeholder templates, a numeric template's dimension-one
  vector multi-field, stored-template materialization and actual numeric
  document parsing. Both fresh parsing and materialization refuse unsupported
  binary quantization. A flat template remains accepted.
- AC-3: `historical_descriptors_round_trip_and_allow_unrelated_mapping_updates`
  passes with both stored constructors. Historical binary labels survive an
  unrelated mapping merge; fresh parsing cannot use `ParseOptions::STORED`
  to bypass the refusal. The REST lifecycle also adds an unrelated field.
- AC-4: `historical_float_segments_keep_their_scores_source_and_write_format_after_reopen`
  passed, alongside the plain flat baseline and the fresh-request HTTP test
  (three tests, 1.68 s; `/tmp/knn-binary-http-recovered.log`). The fixture uses
  public float ingestion, then reconstructs the historical binary label
  without changing segment bytes. It preserves IDs, scores and vector source,
  trains a model from the historical field, reopens, appends a vector whose
  full-float L2 score is 0.8, and reopens again with the same result.

The lifecycle uses a persisted three-second test lease and realtime GET to
open the saved writer shard after restart. Search alone returned 503
`shard_behind_exception` on both the unchanged flat baseline and the historical
labelled fixture. Automatic search recovery after restart is not qualified by
this change; it remains on the separate realtime delivery track. No native
Faiss files or binary quantization/recall parity is claimed.

Workspace artifacts were rebuilt before the final HTTP run: a prior targeted
attempt reused another worktree's binary and ran zero tests; that attempt is
not evidence. Full local gate and hosted CI remain pending, as does merge.
