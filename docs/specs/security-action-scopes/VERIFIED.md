# Action-specific security scopes: evidence

- AC-1: `search_permission_does_not_lift_explain_dls`, `search_permission_does_not_lift_term_vectors_dls` and `search_permission_does_not_lift_multi_term_vectors_dls` pass. The original implementation failed with a hidden document explained (200 instead of 404 in the initial filtering regression) or returned as found. The final conservative contract refuses DLS explain with typed 403.
- AC-2: `an_explain_grant_does_not_require_a_search_grant`, `a_term_vectors_grant_does_not_require_a_search_grant` and `a_multi_term_vectors_grant_does_not_require_a_search_grant` pass; search remains 403 for these identities. Initial code returned 403 naming the ungranted search action for valid document-action grants.
- AC-3: `search_permission_does_not_lift_explain_fls`, `search_permission_does_not_lift_explain_masking`, `search_permission_does_not_lift_term_vectors_fls`, `search_permission_does_not_lift_term_vectors_masking`, `search_permission_does_not_lift_multi_term_vectors_fls` and `search_permission_does_not_lift_multi_term_vectors_masking` pass. No protected term values are returned.
- AC-4: `cargo test -p oss-node --features writer,coordinator --test server security_` passed 157 tests before the final mixed-item test was added; the final filtered run passed all 16 scope tests. `cargo test -p oss-node --features writer,coordinator --test explain_api --test termvectors_api` passed 2 explain and 5 term-vector tests, including open-shard request-count tests. `scripts/gate.sh --no-coverage` passed all build, lint, role, tree and rustdoc checks. The combined-stack qualifications are recorded below; the delivery PR records the rebased exact-head gate. Build-only storage settings do not change assertions or the coverage floor.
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
table are preserved. No deployed service or live policy configuration was used for the fixtures.

## Later read-scope policy changes

- AC-6: `a_tenant_removed_after_authorization_cannot_borrow_a_broader_read_scope` failed on original Action head ec27f4d2 with the tests-only patch: the selected request returned 200 with an unrestricted view instead of 403. Its isolated HTTP fixture calls the real guard, route authorizer and SecurityScope. After successful authorization, it removes the global grant before broadening the index role through supported management APIs, so no intermediate policy grants both global tenancy and an unrestricted read. It requires 403 before the returned view can execute, exact zero additional warm requests/read bytes/written bytes after the update, and normal unrestricted no-tenant behavior under the current policy.

`admission_authorization_and_handler_agree_on_raw_tenant_headers` passed on
clean integrated preparation c6e20e3d. Its one table-driven HTTP test checks
the allocation-free request accessor against admission and authorization for
absent/empty names, mixed-case headers, duplicates, controls, 256 bytes and one
byte beyond. Invalid UTF-8 and illegal HTTP controls retain HTTP 400 before
any stage observes a request. The existing raw-parser unit coverage remains.

The tests-only negative run is retained under `focused/action-context-negative`.
The first fixed build exited 101 because plugin adapters still used the old
guard signature; it ran no tests. After those adapters were corrected, the
clean integrated preparation passed all five selected HTTP cases: the three
read-scope/SQL/PPL transition regressions and both plugin context regressions.
The fixed cases enforce refusal before execution and the exact post-update
zero-request/read-byte/write-byte assertions, with successful no-header cases.

- AC-7: `sql_names_do_not_combine_an_old_tenant_with_later_index_permissions` and `ppl_names_do_not_combine_an_old_tenant_with_later_index_permissions` failed on original Action head ec27f4d2 with the tests-only patch: both selected requests returned 200 with rows instead of 403. Real SQL/PPL normal/explain routes use the real guard, route authorizer and NameGuard over a counted isolated backend. Initial policy grants writable global tenancy but no index permission, or only DLS that SQL refuses. After successful body-route authorization, supported management updates remove tenancy before granting unrestricted index read. The fixture requires 403 before any backend mapping/search call, exact zero warm storage request/read/write delta after the update, and successful no-header current-policy behavior. These fixtures do not claim a stock recording or new audit parity.

- AC-8: `a_grant_with_only_masked_fields_is_not_a_whole_index_grant` failed at the intended `!whole(...)` assertion against the old predicate on publication preparation `08eff0a3` with only the unit test added. The temporary test addition was then restored, leaving that worktree clean. On fixed preparation c6e20e3d, all nine selected plugin-search library tests passed, including mask-only refusal, supplied-tenant checks and explicit absent SDK attribution. The positive unit first establishes a mask-only scope with no DLS or hidden fields, so a denial from another restriction cannot satisfy its oracle.

All three authorization regressions ran on the tests-only baseline: 0 passed,
3 failed at the intended 200-versus-403 response assertion, not at setup. The fixed counterparts subsequently passed on c6e20e3d. Plugin host searches use explicit absent
selection behind `PluginRoute`'s separate refusal of supplied REST selection and
token identity. This is an unsupported-context boundary, not end-to-end SDK
selector propagation; no new audit parity is claimed. Fixed source qualification passed nine plugin-search library cases, five
HTTP transition cases and one metadata table case, with no retry. The later
clean V5 integration `e67e48df` passed all 191 selected Security API cases,
including the Action, plugin, Tenant and Dashboards changes together. These
focused runs do not constitute a workspace coverage result. The delivery PR
records this slice's rebased exact-head full gate, hosted CI and reviews.

## Publication qualification

The reviewed combined Security tree `e5feafe0`, with exact paging prerequisite
`5dc934d94f234fe2ab8359fa8c9d22a7b494febd`, passed the complete local gate:
9,719 tests passed, 88 existing skips, and 95.14% overall line coverage against
the unchanged 95% floor. All six paging-cost cases passed. That result qualified
the disposable combined tree; it was not a separate gate of each original
branch. PR #1646 subsequently landed on main as `6bb10af2`. The delivery PR
records this slice's rebased exact-head local gate, hosted CI and review results.
No test, cost budget, threshold or hook is bypassed.
