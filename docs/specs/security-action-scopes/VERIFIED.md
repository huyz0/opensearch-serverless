# Action-specific security scopes: evidence

- AC-1: `search_permission_does_not_lift_explain_dls`, `search_permission_does_not_lift_term_vectors_dls` and `search_permission_does_not_lift_multi_term_vectors_dls` pass. The original implementation failed with a hidden document explained (200 instead of 404 in the initial filtering regression) or returned as found. The final conservative contract refuses DLS explain with typed 403.
- AC-2: `an_explain_grant_does_not_require_a_search_grant`, `a_term_vectors_grant_does_not_require_a_search_grant` and `a_multi_term_vectors_grant_does_not_require_a_search_grant` pass; search remains 403 for these identities. Initial code returned 403 naming the ungranted search action for valid document-action grants.
- AC-3: `search_permission_does_not_lift_explain_fls`, `search_permission_does_not_lift_explain_masking`, `search_permission_does_not_lift_term_vectors_fls`, `search_permission_does_not_lift_term_vectors_masking`, `search_permission_does_not_lift_multi_term_vectors_fls` and `search_permission_does_not_lift_multi_term_vectors_masking` pass. No protected term values are returned.
- AC-4: `cargo test -p oss-node --features writer,coordinator --test server security_` passed 157 tests before the final mixed-item test was added; the final filtered run passed all 16 scope tests. `cargo test -p oss-node --features writer,coordinator --test explain_api --test termvectors_api` passed 2 explain and 5 term-vector tests, including open-shard request-count tests. `scripts/gate.sh --no-coverage` passed all build, lint, role, tree and rustdoc checks. Final combined-stack gate evidence is reported in the delivery report; the first coverage attempt exhausted this 32 GB environment. Build-only symbol stripping and native bounded profile merging are used for that gate, without changing tests or thresholds.
- AC-5: `dls_term_vectors_refuse_default_statistics_and_artificial_documents`, `dls_multi_term_vectors_refuse_default_statistics_and_artificial_documents`, `dls_explain_refuses_corpus_statistics_in_scoring_queries` and `dls_multi_term_vectors_keep_safe_items_and_refuse_unsafe_item_overrides` pass. The new corpus-statistics tests first failed with 200 responses containing doc_count 3 while DLS matched only 2 documents. The mixed test verifies safe items succeed, statistics/artificial-document overrides get their own security_exception, and a hidden document remains not found.

## Review and scope

Two independent reviews accepted ADR 0095's amendment after identifying the
unfiltered-statistics issue. The response is an explicit low-cost refusal, not a
claim that mixed action restrictions were recorded from stock. The earlier
explain/term-vector specs are updated to this safe subset. No new store call,
cache, propagation task, policy format or setting is added.

Initial measured base: main `3ef6a686d1500238af09eece0563ab601c1ff3aa`, plus
prerequisite hook isolation commit `1984b44f`. Rebased without patch changes
onto main `28af1251` through hook prerequisite `52503b10`; range-diff
confirmed the reviewed production/test patch was preserved. The merged Dashboards routes and k-NN authorization
table are preserved. No merge, release, deployment or live policy change occurred.
