# Verified: index templates are on by default

- AC-1: `a_create_with_templates_on_costs_one_marker_get_more` in crates/node/tests/server/templates_default_cost.rs
- AC-2: `a_booted_node_with_no_variable_serves_the_template_routes_and_not_the_pipeline_routes` in crates/node/tests/server/boot_templates_ingest.rs
- AC-3: `templates_are_on_and_pipelines_off_until_set_and_each_stands_alone` in crates/node/src/boot/config/authoring.rs and `a_booted_node_serves_the_template_and_pipeline_routes_only_when_each_is_set` in crates/node/tests/server/boot_templates_ingest.rs
