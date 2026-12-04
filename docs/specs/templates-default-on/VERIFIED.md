# Verified: index templates are on by default

- AC-1: `a_create_with_templates_on_costs_one_marker_get_more` in crates/node/tests/server/templates_default_cost.rs
- AC-2: `a_booted_node_with_no_variable_serves_the_template_and_pipeline_routes` in crates/node/tests/server/boot_templates_ingest.rs
- AC-3: `templates_and_ingest_pipelines_are_on_and_each_stands_alone` in crates/node/src/boot/config/authoring.rs and `a_booted_node_serves_the_template_and_pipeline_routes_only_when_each_is_set` in crates/node/tests/server/boot_templates_ingest.rs
- AC-4: `a_bulk_that_names_no_pipeline_costs_nothing_more_and_one_that_does_one_get` in crates/node/tests/server/templates_default_cost.rs, `a_run_holds_the_request_pool_only_from_its_first_read_to_its_end` and `a_full_pool_fails_the_read_not_the_run` in crates/node/src/ingest_run.rs, `a_write_holds_the_run_s_buffers_only_once_it_reads_the_pipelines` in crates/node/tests/server/pipeline_assemble.rs
