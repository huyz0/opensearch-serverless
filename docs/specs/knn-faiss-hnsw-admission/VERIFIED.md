# Verification

Local candidate only, not shipped. Its base is now merged main74082bca,
whose tree091e6a215db7c51f917b35054bc55a35ccf44cd4 exactly matched the
provisional prerequisite tree. The unpublished branch was moved normally to
main and its full WIP reapplied from retained stash97d155d5; no force push,
source conversion or source/test drift occurred in that integration. Main’s
post-merge code and docs checks passed for #1705 (9,833 tests/99 skips, no failures or retries reported). No full admission gate is claimed.

- AC-1: `new_engine_contracts_refuse_and_mixed_updates_are_atomic`; focused parser tests and real HTTP fresh explicit/default Faiss400,
  explicit Lucene/methodless200 and mixed mapping-update501 pass. A mixed
  refusal leaves generation and descriptor bytes unchanged. Removing admission produced observed fresh/shared-create200-versus400
  failures; restored source passed. The final full gate remains pending.
- AC-2: `template_substitutions_cannot_create_fresh_faiss_but_legacy_instantiation_remains`; substitutions/case folding, retained legacy prefix, reordered object
  members, array order, duplicate-JSON refusals, safe non-Faiss tail additions
  and removal/reintroduction checks pass. The booted shared-component create
  test passes without granting a new index a historical exception. Existing
  legacy template build remains allowed; dynamic vector-array document input
  still gives its existing precise unsupported refusal, preserving priority.
  This is not new dynamic vector-array support.
- AC-3: `legacy_faiss_and_omitted_engine_graphs_keep_scores_through_append_merge_and_reopen`; all four stored-origin parser regressions and its real metadata HTTP
  regression pass with this policy. The explicit legacy lifecycle case now passes (7.132s), with two
  stored-engine variants, eight public refreshed appends each, observed segment
  reduction, unchanged nearest IDs/scores/source and reopen. Existing binary
  history and flat reopen cases also pass. Fixtures reconstruct historical
  labels over native Lucene files, not stock native Faiss files.
- AC-4: `a_model_mapped_index_is_written_searched_and_pins_its_model`; the real model-backed IVF boot test passed in3.043s: training,
  model-mapped index, write/search and in-use model deletion. The related
 39-case selection passed38 and failed only the old fresh-flat200 expectation,
  since updated to the deliberate fresh400 refusal. The later 147-case affected Node selection passed, including model-backed IVF. The final full gate is still required. No general recall/PQ claim.
- AC-5: `the_stock_accepted_faiss_create_is_refused_without_running_dependent_searches`; the unchanged stock-create HTTP differential passed0.039s. It
  sends the recorded create through a raw HTTP target, including index.knn,
  and asserts stock200/Rust400 plus absent index. Its23 dependent ingest/search
  observations are explicitly NOT-RUN, not reported as parity passes. Five
  remaining admin observations retain their own separately qualified fixtures.
- AC-6: `wide_and_deep_comparisons_fit_the_caller_reservation`; first complete Doc feedback passed301 tests/3existing skips in1.992s;
  all5 selected REST tests passed in0.221s. Comparator peak fits its computed
  reference-array bound for widths0,1,16,256,4096 and depths0,1,2,4,8. Lazy
  no-template/identical-template paths do not invoke comparison reservation.
  Public reorder admission with a704KiB request pool returns typed429, with
  GET1, every other operation0, payload+8 read bytes and unchanged descriptor.
  Identical-template echo and ordinary large metadata updates succeed under
  the same pool. No-op/refusal GET1; scalar change GET1/PUT1; other operations0.
  All3 Node mapping-CAS tests pass0.016s, including rival removal of
  grandfathered eligibility and the existing four-attempt bound.
  Planting unconditional4x metadata reservation produced an observed scalar
 429-versus200 regression; restored six-case REST selection passed0.222s.
  Both independent final source reviews found no blockers; their two minor
  template contract distinctions are now documented and tested. The complete local mutation inventory is now qualified below. The normal full push gate, actual automated review and hosted/main checks remain pending.

Initial source-only oracles exposed malformed generated engine-omission JSON,
a duplicate-key setup the existing parser rejects, and an attempted positive
vector-array-template ingestion that is already unsupported. Those oracles were
corrected to the actual contract. The broad parser run then exposed seven old
fresh-Faiss/flat positive expectations; these now distinguish stored descriptor
rendering from explicit new-input refusal. Original stock recordings are intact.

The new tight-pool fixture initially could not start the unchanged four-worker
HTTP edge: its resident buffers alone charge491552 bytes. Source inspection of
server startup and normal chunk/descriptor reservation established the fixture's
704KiB pool. This changes no existing or production budget. The unconditional comparison-reservation plant was subsequently observed
failing the endpoint with429 versus required200; restored source passes.

Logs: /tmp/knn-faiss-doc-initial.log,
/tmp/knn-faiss-doc-oracles.log,
/tmp/knn-faiss-doc-broad-initial.log,
/tmp/knn-faiss-doc-broad.log,
/tmp/knn-faiss-node-initial.log,
/tmp/knn-faiss-node-feedback.log,
/tmp/knn-faiss-node-budget-feedback.log.

This policy preserves existing native Lucene graphs. It does not add native
Faiss graph/model interchange, stock Faiss recall, or model-free extended IVF.

A warm writer failed a newly mapped keyword-field append with a keyword/text
conflict503. A disposable explicit-Lucene control reproduced the same failure;
its exact source and log are retained in /tmp/knn-faiss-warm-mapping-control.rs
and .log. No Faiss-specific cause or production impact is inferred. The graph
lifecycle keeps appends on the existing vector field and exercises the new
scalar after reopening, explicitly leaving general warm mapping propagation
unqualified. No budget, durability assertion or vector numerical oracle was
relaxed. A new source check initially compared JSON107.0 with integer107; it
now checks all three exact numeric components as existing derived-source tests do.

Additional logs: /tmp/knn-faiss-stock-differential.log,
/tmp/knn-faiss-node-broad-initial.log,
/tmp/knn-faiss-legacy-lifecycle.log (initial warm-mapping failure),
/tmp/knn-faiss-legacy-lifecycle-bounded.log (JSON numeric representation oracle),
/tmp/knn-faiss-legacy-lifecycle-final.log (all5 passed).

Both round-two independent source reviews found no BLOCKING issues. They
identified two MINOR contract distinctions now made explicit: removing legacy
Faiss templates requires a nonempty non-Faiss replacement under the existing
empty-list merge limitation; reordered semantic template echoes may rewrite the
descriptor at GET1/PUT1 while preserving vector files. Characterization/cost
oracles passed:5 Doc cases0.009s and4 REST cases0.223s, including the
GET1/PUT1/read-byte assertion and semantic descriptor equality. No production
semantics were broadened to resolve these documentation findings.

Changed-library clippy passed for Doc, Coordinator and Node with all features
and -Dwarnings (77s). Controlled plants restored byte-identical source in
finally blocks: /tmp/knn-faiss-plant-admission.log (2failures, both200versus400),
/tmp/knn-faiss-plant-unconditional-reservation.log (429versus200),
/tmp/knn-faiss-plants-restored.log (6passed).

First complete Doc mutation inventory:61tested in15minutes,53caught,2compile-time
unviable and6surviving. This is retained as a failed qualification, not a pass.
The survivors exposed absent positive existing-object/multifield coverage,
unrelated non-Faiss multi-field templates, arrays of objects in comparator
accounting/equivalence, and obvious template-name mismatch without scratch.
New positive/negative, array-order/length and actual allocation cases are added.
The complete rerun passed as recorded below.

Mutation regression feedback on merged main74082bca passed12 Doc cases0.248s:
root/object/multifield privilege boundaries (explicit and omitted engines),
unrelated scalar and explicit-Lucene template controls, no-scratch obvious
prefix mismatches, and measured arrays-of-objects comparison bounds. A first
compile used a nonexistent FieldType::Long variant; its assertion now checks
the public type name. Real REST breaker metadata also passed0.215s: exact
704KiB limit, wanted bytes above that limit, and TRANSIENT durability.
The complete mutation rerun passed as recorded below; the initial six survivors are retained as failed qualification evidence.

Complete final local mutation qualification on merged main74082bca: Doc61
in15minutes,59caught/2compile-time-unviable; Coordinator5 in36s,3caught/2unviable;
Node2 in3minutes,2caught. Aggregate68:64caught/4unviable, zero survivors or
timeouts. All baselines passed. The initial Coordinator run had one survivor
(removing the typed comparison-breaker429 status); a real planner callback
regression now checks typed429 and its positive Replace control. Production
source was unchanged by these coverage additions. Every in-place mutation
restored source byte-identically to the staged pristine checkpoint.

Logs: /tmp/knn-faiss-doc-mutants-final.log,
/tmp/knn-faiss-coordinator-mutants-rerun.log,
/tmp/knn-faiss-node-mutants-final.log. Initial failed inventories remain in
/tmp/knn-faiss-doc-mutants.log and
/tmp/knn-faiss-coordinator-mutants-final.log. No mutation failure was hidden
by a passing wrapper or resolved by weakening an existing oracle.

- AC-7: `with_the_setting_on_a_new_faiss_hnsw_field_is_admitted_as_the_stock_plugin_does` and `with_the_setting_on_a_faiss_template_is_admitted_and_off_it_refuses` (parser, both modes); `a_stock_faiss_hnsw_mapping_is_admitted_by_default_and_refused_with_the_setting_off` (booted node, setting flipped through `PUT /_cluster/settings`). The existing refusal tests run with the setting off.
