# Verification

Local candidate on main c8be772a; not pushed or merged. No codec, persisted
marker or fresh-admission change. ADR0086 and the mapping merge invariants
remain the format contract.

- AC-1: `unrelated_updates_preserve_omission_and_all_parameters_in_each_mapper_position` observed pre-fix red: all three initial origin regressions failed. Final
  four Doc tests pass (0.007s), including a cloned marked leaf whose explicit
  override must remain visible. Full default Doc suite:295 passed,3 skipped
  (2.052s, before the final test-only strengthening; production unchanged).
- AC-2: `echoes_keep_stored_origin_and_changed_fixed_methods_still_refuse` and the actual mapping HTTP regression passed (0.018s): seeded historical descriptor,
  GET/PUT echo, unrelated scalar update, effective reader-field equality,
  changed immutable method400 and atomic descriptor preservation.
- AC-3: `explicit_stored_engines_stay_explicit_and_old_binary_fields_keep_metadata` preserves fresh admission; echo and refusal: GET1, all other operations0. Scalar update: GET1/PUT1,
  all other operations0. Read-byte oracle includes the existing tagged
  register's eight-byte generation header in addition to descriptor payload.
  An initial new oracle omitted that header and failed296 versus288; the
  register format was inspected before correcting the new assertion.
- AC-4: `cargo clippy -p oss-doc --all-targets --all-features -- -D warnings` passed before the mechanical render split. Two independent round-two reviews
  found no blocker; their shared minor requested the marked-leaf explicit
  override test, now strengthened and passing.
- Logs: /tmp/knn-engine-origin-red.log,
  /tmp/knn-engine-origin-final-tests.log,
  /tmp/knn-engine-origin-doc-regressions.log,
  /tmp/knn-engine-origin-http-corrected.log,
  /tmp/knn-engine-origin-clippy.log.

- AC-5: NOT-RUN: complete diff mutations, post-split runtime, broader relevant REST regressions, full local gate,
actual automatic PR review and hosted/main checks remain pending. This does
not qualify new Faiss admission, HNSW query controls or binary encoding parity.

The module-size check required moving the existing leaf renderer to its own
module; both final static reviewers confirmed identical rendering behavior and
caught the sibling-private configured helper. Its visibility is now restricted
to the parent mapping module. Fresh compilation/qualification follows.
