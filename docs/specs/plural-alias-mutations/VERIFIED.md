# Index-scoped plural alias mutations verification

Stock OpenSearch 3.10.0 accepted both plural write methods and returned `{"acknowledged":true}`. DELETE on the plural path returned the same acknowledgement. Linux verification ran `cargo test -p oss-node --features writer,coordinator --test server plural_alias_mutations`. Both tests failed before the route registration and passed afterward.

- AC-1: `plural_alias_mutations_match_singular_responses_and_store_costs` drives all three methods over HTTP, compares acknowledgements, reads back the write-index option and confirms removal.
- AC-2: `plural_alias_mutations_match_singular_responses_and_store_costs` compares all metered object-store operations for equivalent mutations and requires zero LISTs.
- AC-3: `plural_alias_mutations_require_all_access` grants a restricted user the alias administration action for the named index, checks that each method still returns 403, and checks that a user with all_access succeeds.
