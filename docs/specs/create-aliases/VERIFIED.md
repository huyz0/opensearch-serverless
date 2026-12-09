# Verified: aliases in the create body

Run on 2026-12-09 in a Linux sandbox: `cargo test -p oss-node --features writer,coordinator,reader --test server` (1182 passed; `boot_peer_view` failed once in the full run and passes alone, the security create-alias test failed before the identity refusal was added and passes now). Not run red first: before this change the body was refused with 501, which `what_cannot_be_created_writes_nothing` pinned and now pins with `routing`.

- AC-1: `a_create_adds_the_index_to_each_alias_it_names` in crates/node/tests/server/rollover_route/create_aliases.rs
- AC-2: `a_second_index_joins_an_alias_the_first_made` in crates/node/tests/server/rollover_route/create_aliases.rs
- AC-3: `what_an_alias_cannot_do_here_is_refused_before_the_index_exists` in crates/node/tests/server/rollover_route/create_aliases.rs
- AC-4: `an_alias_that_cannot_be_added_is_told_with_the_index_named_as_made` in crates/node/tests/server/rollover_route/create_aliases.rs
- AC-5: `an_index_created_with_an_alias_is_not_made_for_a_user_who_may_only_create` in crates/node/tests/server/security_authz/write_identifiers.rs (asserts a non-2xx; passes through the 501 here)
