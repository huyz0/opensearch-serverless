# Multi-get security evidence

Focused fixture results below are edit feedback, not full-gate qualification.
The official-image UI rerun and final gate remain pending. The rebased server run
passed 11/11, including both slow real-alias tests, on 2026-12-05. Its first cost
measurement caught background publisher bytes; this isolated fixture now holds
the publisher interval at one hour, so the exact-zero sample measures reads.
Production settings and budget thresholds are unchanged.

- AC-1: `a_limited_multi_get_reader_keeps_order_missing_documents_and_source_selection` passed in `mget-expanded-v2` (10/10 focused server tests).
- AC-2: `a_denied_body_override_refuses_every_item_without_store_traffic` passed with exact zero warm requests and read/written bytes. `warm_direct_and_alias_batches_add_no_store_requests_or_bytes` passed using injected in-memory alias resolution (not the real descriptor alias GET) for one and 100 documents with all per-kind counters unchanged.
- AC-3: `a_multi_get_alias_and_its_target_need_permission_together` and `an_unverifiable_alias_cannot_disclose_members_or_release_a_partial_batch` passed (single and mixed batches, both orders, refresh enabled). The latter failed before the generic refusal. `complementary_alias_and_target_grants_from_two_snapshots_never_combine` and `a_resolved_alias_cannot_redirect_a_later_fetch_to_an_unchecked_target` passed in the request-stage fixture.
- AC-4: `another_actions_unrestricted_grant_cannot_remove_mget_restrictions`, `every_document_or_field_restriction_is_an_explicit_multi_get_refusal` and `all_access_does_not_erase_a_conflicting_field_scope` passed. DLS, FLS and masking refused without requests or bytes, including `_source:false`.
- AC-5: `a_local_permission_removal_refuses_a_previously_warm_multi_get`, `a_selected_tenant_removed_during_resolution_cannot_reach_a_document`, `an_unavailable_locally_revoked_snapshot_is_not_an_unfiltered_fallback`, `a_read_only_global_selection_allows_multi_get`, `a_missing_body_authorizer_refuses_an_identity_but_security_off_http_still_works` and `token_backend_roles_reach_multi_get_authorization` passed in focused runs.
- AC-6: `a_body_refusal_is_audited_without_credentials_query_or_body` passed for both 403 and 501 in the 11-test rebased server run.

The former Dashboards startup blocker `_meta` was already fixed by PR #1667.
The baseline official 3.10.0 UI reached Home as a nonadministrator, but its
saved-object multi-get returned 403. Successful saved-object reads and final UI
costs are NOT-RUN until the updated binary is tested. No stock differential
multi-get authorization recording is claimed.

- AC-7: `the_maximum_batch_reserves_scratch_before_allocation_and_releases_it` failed before the reservation (200 instead of 429), then passed with the reservation in the nine-test `mget-memory-v3-green` run on 2026-12-05. A maximum batch returns 429 under pool pressure and 200 after pressure is released, with no retained reservation after either response.
