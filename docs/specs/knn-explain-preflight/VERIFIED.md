# Verification

Local candidate rebased onto main b4181914; not pushed or merged. This isolates the actual
#1691 automatic-review finding from the HNSW query-effort feature.

- AC-1: `get_and_post_explain_refuse_before_any_ann_execution` first observed
  real GET /kn/_explain/doc.0 red:400 but vector queries0to1. The reader guard
  stopped execution, but a new cold POST oracle then failed GET2/GetRange7
  with default warming enabled. The shared preflight now runs in Node before
  shard opening, after parsing/access/scope and the existing64KiB reservation.
  Direct Reader callers also preflight their already-open shard.
- AC-2: `unsupported_vector_explanations_never_prepare_a_query_or_fetch_vector_bytes`
  covers top-k, radial, knn_score and the existing prepared wrappers; bool
  clauses and named queries are included. Both tests preserve matched and
  unmatched lexical explanations, ordinary expression scripts' existing
  typed400 refusal, and percolate refusal priority even with a vector sibling.
  An unrun expression200 test assumption was corrected after independent
  source review traced the existing Extended-clause refusal; no explanation
  support was added.
- AC-3: `get_and_post_explain_refuse_before_any_ann_execution` now uses four
  independent cold fixtures: GET/POST with at-open warming enabled/disabled.
  All additional operations, read bytes and vector executions are0 for the
  unsupported refusals, both cold and warm. This direct SearchService fixture
  has no alias/security lookup reads; those existing preflight checks remain
  before this guard. These are emulator measurements, not production S3 cost.
- AC-4: `cargo nextest run -p oss-reader -p oss-node --all-features --test knn_explain_preflight --no-fail-fast --no-tests fail`
  passed both final tests in0.298s, including the actual cold-method and
  percolate-priority oracles. Vector detection borrows the existing visitor;
  no target clone or vector-node Vec is added. Existing percolate detection
  retains its prior allocation under the existing explanation reservation.
  Earlier unsupported-error precedence can precede cold shard/mapping lookup.
- AC-5: `cargo nextest run -p oss-reader --all-features --lib --test it -E 'test(knn) | test(explain)' --no-fail-fast --no-tests fail`
  passed83 in0.233s. Node server/explain_api selection passed42 in12.000s,
  including access-scope tests, model training, unchanged methodless mapping
  and lexical document explanations. Two final independent source reviews
  are clear. Whole-diff mutations, full normal gate, actual automated review
  and hosted/main receipts remain required before merge.

Logs: /tmp/knn-explain-reader-red.log, /tmp/knn-explain-http-red.log,
/tmp/knn-explain-cold-red.log, /tmp/knn-explain-final-precedence.log,
/tmp/knn-explain-final-reader-regressions.log,
/tmp/knn-explain-final-http-regressions.log. No stock vector-explanation parity,
new vector format or query-effort behavior is claimed by this slice.

Whole-diff mutation qualification:6candidates,4caught/2compile-time unviable,
0survivors/timeouts,2minutes. Targeted Reader/Node test binaries were selected
for build and execution; the default Reader-package oracle independently
asserts the exact vector-refusal class/reason. A selective guard-removal plant
was observed red (query_shard_exception versus the required
illegal_argument_exception), then restored source passed both tests in0.069s.
Logs /tmp/knn-explain-targeted-mutants.log,
/tmp/knn-explain-reader-guard-plant.log, /tmp/knn-explain-final-restored.log.
An initial command restricted execution but overbuilt all package test binaries;
that unqualified baseline build was interrupted, and the corrected command
restricted both build and execution. No inventory or assertion was weakened.
The normal pre-push full gate and hosted/main receipts remain required.

The Node port-map row sits beside its endpoint row so unrelated append-only
metadata rows can integrate without a source or target-registration change.
