# Verified: regexp flags

Run 2026-12-10 in a Linux cloud sandbox (emulator store, so numbers are provisional). Coverage and mutants were not run in the sandbox. lucene-rust carries the engine side (PR 726).

- AC-1: `regexp_reads_its_flags_and_its_determinization_limit` in crates/reader/src/dsl/queries/parse_tests.rs
- AC-2: `an_operator_whose_flag_is_off_is_an_ordinary_character` in crates/node/tests/it/search_regexp_flags.rs
- AC-3: `a_wildcard_field_is_refused_until_the_setting_is_on_then_searches_by_pattern` in crates/node/tests/server/boot_wildcard.rs

Not run: stock recordings of `INTERSECTION`, `EMPTY`, `ANYSTRING` and `INTERVAL` behaviour (only `NONE` over `a.c` and a limit of 100 are recorded, and both equal the default answer); `max_determinized_states` is not enforced.
