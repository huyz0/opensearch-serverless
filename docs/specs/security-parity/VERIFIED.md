# Security plugin parity: evidence

- AC-1: `a_request_reaches_the_upstream_whole_and_its_answer_comes_back`
- AC-2: `nothing_stored_leaves_every_domain_on`
- AC-3: `a_write_is_refused_until_the_cluster_setting_allows_it`
- AC-4: `a_body_the_plugin_would_refuse_stores_nothing`
- AC-5: `the_static_administrator_signs_in_whatever_is_stored`
- AC-6: `the_answer_is_what_is_enforced_and_a_patch_edits_it`
- AC-7: `a_stored_document_that_does_not_check_leaves_the_node_serving_the_defaults`
- AC-8: `roles_enabled_opens_the_management_api_to_the_roles_it_lists`
- AC-9: `reading_the_stored_configuration_costs_one_marker_an_interval_and_none_between`
- AC-15.1: `a_tenants_objects_are_its_own`, `bulk_and_mget_bodies_read_the_same_namespace`
- AC-15.2: `another_tenants_index_and_unlisted_routes_are_refused`
- AC-15.3: `two_tenants_whose_names_collide_never_share_an_index`
- AC-15.4: `a_warm_tenant_request_makes_the_requests_of_its_physical_twin`
- AC-15.5: `the_capability_answers_follow_the_cluster_setting`
- AC-15.6: `a_tenants_objects_are_its_own`
- AC-15.5 (PUT and securityconfig): `put_tenancy_config_stores_the_settings_and_securityconfig_follows_them`; `_msearch`: `msearch_headers_read_the_same_namespace`
