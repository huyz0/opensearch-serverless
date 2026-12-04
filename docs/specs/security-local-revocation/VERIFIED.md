# Security local revocation: evidence

- AC-1: `local_credential_revocations_fail_closed_when_the_reload_fails` and `a_revoked_admin_mapping_cannot_reuse_its_cached_privileges` pass. DELETE, PUT, single PATCH and bulk PATCH reject stale successful credentials during reload failure; recovery checks old/new credentials and remaining grants.
- AC-2: `a_lost_delete_response_still_invalidates_the_local_snapshot` and `a_partial_bulk_patch_invalidates_each_committed_revocation` pass. Corrected management-error assertions are HTTP 500; a second run against unchanged baseline `389a1701` failed at revoked-user login 200 versus expected 401 in both cases, proving the intended regressions.
- AC-3: `two_nodes_and_a_restart_preserve_the_outage_revocation_bound` passes: local refusal is immediate, the peer refuses at exactly three intervals, restart refuses before reading policy, and recovery denies the revoked credentials on both nodes.
- AC-4: `revocation_and_recovery_keep_the_request_and_byte_budget`, `a_lost_delete_response_still_invalidates_the_local_snapshot`, `a_partial_bulk_patch_invalidates_each_committed_revocation` and `a_bulk_patch_invalidates_once_at_its_outcome_without_per_document_reloads` pass. Exact request rows: cold 5, warm 0, DELETE 3, failed reload 1, backoff 0, recovery 5, uncertain/partial/bulk outcome reload 5 each, idle 0. No LIST/HEAD/ranged GET. Warm/backoff transfer no bytes; recovery reads exactly the changed marker's written bytes and reuses the other user's content. The held second write proves zero requests between bulk documents.
- AC-5: `an_assembled_node_answers_every_security_management_fixture_as_the_stock_plugin_did` and `password_changes_and_user_deletion_revoke_as_the_stock_security_plugin_did` pass against recorded stock responses (five CRUD fixtures plus the 13-step account/password/deletion scenario). `an_assembled_node_authenticates_and_authorizes_as_the_stock_plugin_did` also passes on the rebased branch.

## Validation

At `origin/main` `3ef6a686d1500238af09eece0563ab601c1ff3aa` plus this diff:
`cargo test -p oss-node --features writer,coordinator --test server security_`:
149 passed, 0 failed, including merged Dashboards tests. All no-build tree checks
passed. The two independent security/quality reviews accepted the ADR amendment;
their cost feedback led to once-per-batch outcome invalidation and its interleaved
request-budget test.

Earlier full-gate attempts were blocked by paging assumptions on this host;
the reviewed paging-cost portability prerequisite now explicitly qualifies its
eager fallback while retaining demand-paging budgets on capable hosts.

## Publication qualification

The reviewed combined Security tree `e5feafe0`, with exact paging prerequisite
`5dc934d94f234fe2ab8359fa8c9d22a7b494febd`, passed the complete local gate:
9,719 tests passed, 88 existing skips, and 95.14% overall line coverage against
the unchanged 95% floor. All six paging-cost cases passed. That result qualified
the disposable combined tree; it was not a separate gate of each original
branch. PR #1646 subsequently landed on main as `6bb10af2`. The delivery PR
records this slice's rebased exact-head local gate, hosted CI and review results.
No test, cost budget, threshold or hook is bypassed.
