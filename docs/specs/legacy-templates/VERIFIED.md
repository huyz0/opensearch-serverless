# Verified: legacy `_template` writes

- AC-1: `a_legacy_template_is_stored_and_read_in_the_legacy_shape` in crates/node/tests/server/template_legacy.rs
- AC-2: `a_legacy_template_is_applied_at_create_and_off_it_is_not_writable` in crates/node/tests/server/boot_cat_templates.rs
- AC-3: `a_legacy_template_is_removed_and_a_bad_body_refused` in crates/node/tests/server/template_legacy.rs
- AC-4: `a_legacy_template_is_not_a_composable_one` in crates/node/tests/server/template_legacy.rs
- AC-5: `a_legacy_put_makes_the_requests_a_composable_put_makes` in crates/node/tests/server/template_legacy.rs
