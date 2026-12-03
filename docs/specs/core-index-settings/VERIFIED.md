# Verified

- AC-1: `core_settings_the_node_only_stores_are_accepted_and_kept`
- AC-2: `a_key_is_accepted_by_name_or_under_a_prefix_but_not_the_prefix_alone`
- AC-3: `a_bad_core_value_is_refused_and_writes_nothing`, `each_check_takes_its_values_and_refuses_the_rest`
- AC-4: `a_core_setting_that_would_change_behaviour_is_still_refused`
- AC-5: `auto_expand_replicas_is_checked_and_stored_as_dashboards_sets_it`, `each_check_takes_its_values_and_refuses_the_rest` (seen red: the create answered 501 naming `index.auto_expand_replicas`)
