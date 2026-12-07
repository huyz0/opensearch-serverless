# Verification

Local candidate rebased normally onto main f9fe0686 after the verified vector
refresh merge and the concurrent cat-parameter fix. The port-map append conflict retained both rows. Product and test files
are byte-identical to reviewed/tested f6bafc14; no codec, persisted marker or
fresh-admission change. ADR0086 and the mapping merge invariants apply.

- AC-1: `unrelated_updates_preserve_omission_and_all_parameters_in_each_mapper_position`
  was observed red with the other two initial origin regressions. Final four
  focused tests passed, including the cloned marked-leaf explicit override.
  The complete default Doc run passed295/3skips in2.526s after the rendering
  move; the serial mutation baseline also passed all295.
- AC-2: `echoes_keep_stored_origin_and_changed_fixed_methods_still_refuse`
  and real metadata HTTP cover seeded genuine omissions, GET/PUT echo,
  unrelated scalar update, effective reader-field equality, immutable-method
  refusal and atomic descriptor preservation. Final Node index/reindex route
  selection passed60tests in0.269s, including the origin regression.
- AC-3: `explicit_stored_engines_stay_explicit_and_old_binary_fields_keep_metadata`
  preserves fresh admission. Echo/refusal GET1, all other operations0. Scalar
  update GET1/PUT1, all others0. Read bytes equal existing descriptor payload
  plus its tagged eight-byte generation header. An initial new oracle omitted
  the header and failed296 versus288; the register format was inspected before
  correcting it. No existing operation or byte budget was relaxed.
- AC-4: `cargo clippy -p oss-doc --all-targets --all-features -- -D warnings`
  passed after the render split (5.36s). Two independent final source reviews
  confirmed unchanged rendering behavior, marked-leaf override proof and
  private provenance/equality semantics. Their sibling-private configured
  finding was fixed to pub(super) and both reviewers confirmed closure.
- AC-5: `cargo mutants -p oss-doc --all-features --in-place --in-diff /tmp/knn-engine-origin.diff --test-tool nextest --minimum-test-timeout 60 --timeout-multiplier 3`
  completed the51-candidate diff:47caught,4compile-time unviable,0survivors or
  timeouts in12minutes. The four unviable cases are two invalid let-chain OR
  mutations and two Mapper-default constructor mutations, not test-strength
  claims. Normal pre-push, actual automatic review and hosted/main receipts
  belong to the associated PR and remain required before merge.

An earlier mutation attempt overlapped other-worktree builds sharing a target
and failed its unmutated baseline; no mutants were tested or qualified. After
an official Doc artifact clean and serial rebuild, the unchanged source/tests
passed baseline and the complete inventory. Builds now run serially across
these worktrees. Failed and successful logs are both retained.

Logs: /tmp/knn-engine-origin-red.log,
/tmp/knn-engine-origin-final-doc.log,
/tmp/knn-engine-origin-final-http.log,
/tmp/knn-engine-origin-final-clippy.log,
/tmp/knn-engine-origin-final-mutants.log (invalid baseline),
/tmp/knn-engine-origin-isolated-mutants.log (complete qualification).
This does not qualify fresh Faiss admission, HNSW query controls, binary
quantization or native Faiss file/model interoperability.
