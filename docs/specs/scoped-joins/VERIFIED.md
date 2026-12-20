# Scoped join verification

- AC-1: `only_scoped_joins_take_one_nonempty_string_prefix` checks both names, invalid values, duplicate keys, a UTF-8 prefix and ordinary query rejection.
- AC-2: `scoped_joins_use_the_shared_parent_id_across_refreshes` exercises two segments, unrelated child IDs and a shared prefix.
- AC-3: `scoped_joins_use_the_shared_parent_id_across_refreshes` checks score propagation and child-count limits.
- AC-4: `scoped_joins_budget_map_and_dictionary_scratch` checks the reservation and arithmetic saturation. `parents_and_children_are_found_by_each_other_s_matches` checks ordinary joins.
