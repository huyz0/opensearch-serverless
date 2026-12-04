# Verified: security dashboards routes

- AC-1: `dashboardsinfo_tells_dashboards_who_and_that_tenancy_is_off` and `dashboardsinfo_answers_a_user_with_no_admin_role` in crates/node/tests/server/security_dashboards.rs
- AC-2: `the_tenancy_config_is_read_by_an_administrator_and_not_changed` in crates/node/tests/server/security_dashboards.rs

The response contract is extended by [pinned capability evidence](../security-dashboards-capabilities/VERIFIED.md). Original route checks do not establish a real Dashboards login.
