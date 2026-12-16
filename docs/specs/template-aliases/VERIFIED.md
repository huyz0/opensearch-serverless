# Verified: template aliases

Run on 2026-12-09 in a Linux sandbox: `cargo test -p oss-node --features writer,coordinator,reader --test server` (template filter 48 passed; full run was green apart from the legacy-template test updated here) and `cargo test -p oss-coordinator`. Not run red first: the old tests pinned the refusals and were changed with the behaviour.

- AC-1: `a_create_joins_the_aliases_of_its_template_and_components` in crates/node/tests/server/index_route/template_aliases.rs
- AC-2: `an_alias_of_the_request_replaces_the_template_one_of_its_name` in crates/node/tests/server/index_route/template_aliases.rs
- AC-3: `what_a_template_alias_cannot_be_is_refused_and_stored_nothing` in crates/node/tests/server/template_route/stored_checks.rs
- AC-4: `template_aliases_come_first_and_a_request_alias_of_the_name_replaces_them` in crates/coordinator/tests/it/index_create_inherit.rs
- AC-6: `an_index_placeholder_in_a_template_alias_is_the_index_name` in crates/node/tests/server/index_route/template_aliases.rs (run 2026-12-09)
