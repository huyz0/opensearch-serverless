# Verified: SQL query settings route

- AC-1: `settings_read_the_live_switches_and_size_limit` in crates/node/tests/server/sql_settings.rs
- AC-2: `the_query_settings_write_turns_sql_off_and_on_and_refuses_the_rest` in crates/node/tests/server/boot_plugin_switches.rs
- AC-3: `every_registered_route_has_an_action_row` in crates/node/tests/server/security_authz.rs
