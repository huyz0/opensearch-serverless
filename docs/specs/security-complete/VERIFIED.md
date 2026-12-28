# Security plugin, complete and native: evidence

## Acceptance evidence, slice 1

- AC-1: `a_list_holds_every_document_as_a_read_renders_it` and `an_empty_kind_lists_as_an_empty_object` in crates/node/tests/server/security_patch.rs; the same names in crates/coordinator/tests/it/security_patch.rs
- AC-2: `a_list_costs_a_marker_and_a_get_a_document` in crates/node/tests/server/security_patch.rs
- AC-3: `a_list_over_the_bound_is_refused_whole` in crates/node/tests/server/security_patch.rs
- AC-4: `patch_applies_each_operation`, `a_patch_that_makes_an_invalid_document_changes_nothing` and `a_patch_of_the_wrong_shape_is_400` in crates/node/tests/server/security_patch.rs; `the_recorded_messages_are_the_plugins` in crates/coordinator/tests/it/security_patch.rs; `a_patch_that_makes_an_invalid_document_is_refused_as_a_put_would` in crates/coordinator/tests/it/security_patch.rs
- AC-5: `a_patch_of_an_absent_document_is_404` and `a_patched_password_is_stored_as_a_hash` in crates/node/tests/server/security_patch.rs
- AC-6: `a_bulk_patch_changes_several_documents`, `an_invalid_operation_in_a_bulk_patch_writes_nothing` and `removing_what_is_not_there_changes_nothing` and `a_bulk_patch_over_100_documents_is_refused` in crates/node/tests/server/security_patch.rs
- AC-7: `a_patch_costs_what_a_replacing_put_costs` in crates/node/tests/server/security_patch.rs
- AC-8: `listing_a_kind_is_refused_to_a_user_and_served_to_an_administrator` in crates/node/tests/server/security_authn.rs; `every_registered_route_has_an_action_row` in crates/node/src/security_authz.rs
- AC-9: `with_security_off_no_guard_is_installed` in crates/node/src/admin_assemble.rs

## Slice 2

- AC-10: `the_built_in_set_is_the_recorded_one` in crates/coordinator/tests/it/security_builtin.rs; `a_list_holds_the_built_in_documents_with_their_flags` and `a_built_in_is_read_by_name_without_a_store_request` in crates/node/tests/server/security_builtin.rs
- AC-11: `a_change_to_a_shipped_document_is_refused_as_the_plugin_refuses_it` in crates/coordinator/tests/it/security_builtin.rs; `a_built_in_cannot_be_written_patched_or_deleted` and `a_bulk_patch_naming_a_built_in_writes_nothing` in crates/node/tests/server/security_builtin.rs
- AC-12: `a_mapping_for_a_built_in_role_is_accepted` in crates/node/tests/server/security_builtin.rs; `a_reserved_role_grants_what_the_plugin_grants` in crates/coordinator/tests/it/security_builtin.rs
- AC-13: `no_user_or_mapping_is_shipped` in crates/coordinator/tests/it/security_builtin.rs; `no_demo_user_is_shipped` in crates/node/tests/server/security_builtin.rs

## Slice 3

- AC-14: `securityconfig_answers_the_effective_configuration` in crates/node/tests/server/security_config_api.rs
- AC-15: `the_configuration_that_stock_keeps_closed_is_403_and_makes_no_request` in crates/node/tests/server/security_config_api.rs
- AC-16: `permissionsinfo_names_the_caller` in crates/node/tests/server/security_config_api.rs
- AC-17: `flushing_the_cache_makes_the_next_request_read_the_sets` and `a_user_without_admin_access_is_refused_every_one_of_these_routes` in crates/node/tests/server/security_config_api.rs

## Slice 4

- AC-18: `account_answers_the_recorded_shape` and `the_account_of_the_administrator_is_reserved` in crates/node/tests/server/security_account.rs
- AC-19: `a_user_changes_its_own_password`, `a_wrong_current_password_changes_nothing`, `a_malformed_password_change_is_400` and `the_administrator_cannot_change_a_stored_password` in crates/node/tests/server/security_account.rs; `a_password_change_needs_both_strings` in crates/coordinator/tests/it/security_info.rs
- AC-20: `a_user_without_admin_access_reads_its_own_account` in crates/node/tests/server/security_account.rs; `every_registered_route_has_an_action_row` in crates/node/tests/server/security_authz.rs

## Slice 5

Tokens are minted by `fixtures/security-jwt/mint.py` (PyJWT and `cryptography`), not by the verifier.

- AC-21: `each_key_type_authenticates_its_tokens`, `a_token_that_is_not_valid_is_401` and `the_key_decides_the_algorithm` in crates/node/tests/server/security_jwt.rs; `every_rule_refuses`, `a_lifetime_over_the_bound_is_refused` and `only_a_plain_algorithm_header_is_read` in crates/coordinator/tests/it/security_jwt.rs
- AC-22: `a_token_acts_with_the_roles_its_claim_maps_to` and `concurrent_tokens_for_one_subject_do_not_share_roles` in crates/node/tests/server/security_jwt.rs; `a_token_identity_takes_roles_only_from_its_backend_roles` in crates/coordinator/tests/it/security_jwt.rs
- AC-23: `a_token_cannot_claim_a_stored_users_name` and `a_token_does_not_run_bcrypt_or_read_the_store` in crates/node/tests/server/security_jwt.rs; `a_subject_naming_a_user_or_the_administrator_is_inadmissible` in crates/coordinator/tests/it/security_jwt.rs
- AC-24: `authinfo_and_account_answer_a_token_identity` and `securityconfig_lists_the_jwt_domain_without_its_key` in crates/node/tests/server/security_jwt.rs; `authinfo_of_a_token_identity_lists_its_roles` and `securityconfig_adds_the_domain_with_the_key_redacted` in crates/coordinator/tests/it/security_jwt.rs
- AC-25: `without_a_key_a_token_is_401` in crates/node/tests/server/security_jwt.rs, and the existing authn suite for basic
- AC-26: `a_token_signed_by_a_discovered_key_authenticates`, `a_token_without_a_kid_is_tried_against_the_keys` and `the_issuer_is_the_discovery_documents` in crates/node/tests/server/security_oidc.rs, `a_header_gives_its_alg_and_its_kid` in crates/coordinator/tests/it/security_jwt.rs
- AC-27: `before_the_first_fetch_tokens_are_401_and_basic_works`, `a_failed_refresh_keeps_the_last_good_keys` and `keys_older_than_a_day_without_a_refresh_are_dropped` in crates/node/tests/server/security_oidc.rs
- AC-28: `an_unknown_kid_is_refused_and_asks_for_one_refresh_a_minute` and `a_rotated_key_works_after_the_refresh` in crates/node/tests/server/security_oidc.rs, `the_task_fetches_at_start_and_again_when_asked` in crates/node/src/security_oidc.rs
- AC-29: `a_shared_secret_in_the_key_set_verifies_nothing`, `keys_that_cannot_sign_are_skipped` and `a_token_claiming_another_keys_kid_is_refused` in crates/node/tests/server/security_oidc.rs, `only_keys_that_can_sign_are_taken` in crates/node/src/security_jwks.rs
- AC-30: `the_fetch_is_https_or_loopback_only` and `an_answer_over_the_bound_is_refused` in crates/node/src/security_fetch.rs, `a_discovery_document_without_a_jwks_uri_is_refused` in crates/node/src/security_oidc.rs, `a_key_set_is_cut_at_32_keys` in crates/node/src/security_jwks.rs
- AC-31: `securityconfig_lists_the_openid_domain` in crates/node/tests/server/security_oidc.rs, `securityconfig_names_the_openid_domain_by_its_url` in crates/coordinator/tests/it/security_jwt.rs, `an_oidc_address_configures_the_domain_and_excludes_a_static_key` in crates/node/src/boot/config/tests/security.rs
- AC-32: `a_directory_user_authenticates_with_its_groups_as_roles` and `the_username_attribute_names_the_user` in crates/node/tests/server/security_ldap.rs
- AC-33: `a_wrong_password_is_401`, `an_unknown_user_is_401`, `an_empty_password_makes_no_call`, `a_search_matching_two_entries_is_401`, `an_unreachable_directory_is_401` and `a_garbled_answer_is_401` in crates/node/tests/server/security_ldap.rs
- AC-34: `a_login_name_cannot_change_the_filter` and `a_dn_cannot_change_the_role_filter` in crates/node/tests/server/security_ldap.rs, `an_escaped_value_is_one_equality_assertion` in crates/node/src/security_ldap/filter.rs
- AC-35: `a_stored_user_never_reaches_the_directory` and `a_directory_name_that_a_stored_user_holds_is_refused` in crates/node/tests/server/security_ldap.rs
- AC-36: `a_pass_is_remembered_by_a_keyed_hash`, `a_slow_directory_is_cut_off`, `an_oversized_answer_is_refused` and `roles_are_capped` in crates/node/tests/server/security_ldap.rs
- AC-37: `plain_ldap_is_loopback_only` in crates/node/src/security_ldap/client.rs, `securityconfig_lists_the_ldap_domain_without_its_password` in crates/node/tests/server/security_ldap.rs, `a_ca_file_adds_the_operators_roots` in crates/node/src/security_setting/ldap.rs
- AC-38: `a_directory_that_drips_bytes_is_cut_off_at_the_deadline` and `a_hung_directory_does_not_take_the_slots_of_stored_users` in crates/node/tests/server/security_ldap.rs
- AC-39: `a_dls_role_sees_only_matching_documents_through_search_and_count` and `aggregations_see_only_allowed_documents` in crates/node/tests/server/boot_security_dls.rs; `a_dls_role_filters_its_reads_by_its_query`, `an_unfiltered_role_lifts_the_filter`, `two_dls_queries_are_or_ed` in crates/coordinator/tests/it/security_dls.rs.
- AC-40: `a_user_name_with_a_quote_cannot_change_the_filter`, `the_roles_variable_is_a_list_of_escaped_strings`, `an_unknown_variable_or_unparseable_dls_is_refused` in crates/coordinator/tests/it/security_dls.rs; `an_unparseable_dls_refuses_the_read` in crates/node/tests/server/boot_security_dls.rs.
- AC-41: `a_dls_grant_is_not_a_grant_for_the_routes_that_cannot_filter`, `fls_and_masking_still_grant_nothing`, `an_index_no_role_covers_is_refused` in crates/coordinator/tests/it/security_dls.rs; `a_dls_identity_is_refused_the_routes_that_cannot_carry_the_filter`, `an_unrestricted_identity_is_unchanged_and_an_include_list_shows_only_its_fields` in crates/node/tests/server/boot_security_dls.rs.
- AC-42: `indices_with_different_filters_are_refused_together`, `an_oversized_filter_is_refused`, `a_template_that_expands_past_the_bound_is_refused`, `a_variable_is_only_taken_where_its_value_cannot_restructure_the_query` in crates/coordinator/tests/it/security_dls.rs.
- AC-43: `a_fls_role_gets_hits_without_its_hidden_fields`, `a_fls_role_counts_all_its_documents`, `a_caller_source_filter_cannot_bring_a_hidden_field_back` in crates/node/tests/server/boot_security_fls.rs; `an_exclude_list_names_the_hidden_fields` in crates/coordinator/tests/it/security_fls.rs.
- AC-44: `a_request_that_names_a_hidden_field_is_refused`, `a_request_that_could_return_values_another_way_is_refused`, `a_request_over_visible_fields_is_served`, `a_query_that_can_search_every_field_is_refused`, `a_hostile_wildcard_is_refused_quickly` in crates/node/tests/server/boot_security_fls.rs, `inner_hits_and_top_hits_are_refused_while_a_field_is_hidden` in crates/node/tests/server/boot_security_fls.rs.
- AC-45: `roles_that_hide_different_fields_show_what_any_of_them_shows`, `dls_and_fls_on_one_permission_both_apply`, `include_lists_mixed_lists_and_masked_fields_grant_nothing`, `indices_with_different_hidden_fields_are_refused_together`, `a_filter_alone_cannot_carry_hidden_fields` in crates/coordinator/tests/it/security_fls.rs; `dls_and_fls_on_one_permission_both_apply`, `include_lists_and_masked_fields_grant_nothing` in crates/node/tests/server/boot_security_fls.rs.
- AC-46: `an_identity_without_fls_hides_nothing` in crates/coordinator/tests/it/security_fls.rs; `an_identity_without_fls_is_unchanged` in crates/node/tests/server/boot_security_fls.rs.
- AC-47: `a_refused_login_is_audited_without_secrets` in crates/node/tests/server/boot_security_audit.rs, `a_line_is_json_with_the_event_and_no_more` in crates/node/src/security_audit/tests.rs.
- AC-48: `a_refused_route_is_audited`, `allowed_requests_are_audited_only_when_enabled` in crates/node/tests/server/boot_security_audit.rs, `only_the_enabled_categories_are_written` in crates/node/src/security_audit/tests.rs.
- AC-49: `a_full_queue_drops_and_counts_without_blocking` in crates/node/src/security_audit/tests.rs.
- AC-50: `audit_config_is_readable_by_administrators_only`, `audit_none_writes_nothing` in crates/node/tests/server/boot_security_audit.rs, `none_writes_nothing_and_a_bad_setting_is_named` in crates/node/src/security_audit/tests.rs.
- AC-51: `a_subject_header_without_the_secret_is_ignored_and_stripped` in crates/node/tests/server/boot_security_cert.rs, `the_subject_needs_one_of_each_header_and_the_secret`, `duplicate_subject_or_secret_headers_give_no_subject` in crates/rest/src/head.rs.
- AC-52: `a_verified_subject_acts_as_its_cert_name`, `a_subject_never_collides_with_a_stored_user_or_the_administrator`, `a_certificate_login_is_audited_with_its_source_and_escaped_name` in crates/node/tests/server/boot_security_cert.rs.
- AC-53: `the_edge_forwards_a_verified_subject_and_drops_a_forged_one`, `a_certificate_from_another_ca_fails_the_handshake`, `an_unacceptable_subject_sends_no_header` in crates/edge/tests/it/client_cert.rs, `a_client_cannot_send_the_subject_headers_and_only_a_trusted_pair_is_added` in crates/edge/src/translate.rs, `an_unacceptable_subject_sends_no_name` in crates/edge/src/subject/tests.rs.
- AC-54: `a_role_pattern_grants_matching_tenants_and_the_write_flag`, `a_token_identity_gets_its_roles_tenants`, `authinfo_tenants_are_unchanged` in crates/coordinator/tests/it/security_tenants.rs.
- AC-55: `global_tenants_are_served_and_nonisolated_tenants_are_refused`, `a_tenant_outside_the_set_is_refused_everywhere` in crates/node/tests/server/boot_security_tenants.rs.
- AC-56: `malformed_tenant_requests_are_refused` in crates/node/tests/server/boot_security_tenants.rs, `anything_else_is_malformed`, `one_clean_value_is_the_tenant` in crates/rest/src/tenant.rs.
- AC-57: `authinfo_echoes_the_requested_tenant`, `a_request_without_a_tenant_is_unchanged` in crates/node/tests/server/boot_security_tenants.rs.
- AC-58 (superseded by [tenant refusal evidence](../security-tenant-refusals/VERIFIED.md)): `a_read_only_global_tenant_refuses_index_writes` in crates/node/tests/server/boot_security_tenants.rs, `a_read_only_global_tenant_refuses_an_alias_to_saved_objects` in crates/node/tests/server/security_tenant_refusals.rs, `a_read_only_tenant_refuses_all_index_writes` and `writes_are_by_action_not_verb` in crates/node/src/security_tenant/tests.rs.
- AC-59: `a_token_identity_gets_its_roles_tenants` in crates/coordinator/tests/it/security_tenants.rs, `a_tenant_outside_the_set_is_refused_everywhere` in crates/node/tests/server/boot_security_tenants.rs.
- AC-60: `a_masked_field_is_returned_as_its_digest`, `include_lists_and_masked_fields_grant_nothing` in crates/node/tests/server/boot_security_fls.rs, `masked_digests_match_blake2b_256_with_the_salt`, `masked_paths_cover_arrays_nesting_and_dotted_keys`, `hidden_wins_over_masked` in crates/reader/src/fetch/source_mask_tests.rs, `plain_masked_names_grant_and_are_sorted`, `include_lists_mixed_lists_and_masked_fields_grant_nothing` in crates/coordinator/tests/it/security_fls.rs.
- AC-61: `a_request_that_names_a_masked_field_is_refused`, `a_masked_grant_is_refused_the_routes_that_cannot_mask`, `inner_hits_and_top_hits_are_refused_while_a_field_is_hidden`, `an_identity_without_fls_is_unchanged` in crates/node/tests/server/boot_security_fls.rs, `permissions_with_different_masked_fields_are_refused_together` in crates/coordinator/tests/it/security_fls.rs.
