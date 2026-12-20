# Verification

- AC-1: `preview_builtins_match_stock_tokens_and_storage_counts` compares both HTTP methods with the installed stock Lucene analysis-common 10.5.1 token streams, including the supplementary character, acronym type and removed stop words. The explanation test checks the analyzer name and requested bytes.
- AC-2: `preview_builtins_keep_stop_gaps_and_limits`, `preview_builtins_resolve_mapped_fields`, `preview_builtins_keep_index_analyzer_precedence` and `native_english_keeps_valid_extension_pins_distinct_and_never_substitutes_their_tokens` cover indexed dispatch.
- AC-3: `preview_builtins_match_stock_tokens_and_storage_counts` compares all seven operation counts. `setup_refuses_one_byte_below_and_runs_at_its_reservation_limit`, `cold_and_warm_english_http_setup_fit_the_fixed_reservation` and `preview_builtins_charge_explained_bytes_before_expanding` cover setup, observed heap and response expansion.

In the isolated Linux allocator test the first Classic request peaked at
419,958 bytes, above the initial 256 KiB estimate. With 512 KiB reserved
for setup it passed. A 131,073-byte token exercised scanner growth and
peaked at 797,913 bytes against a 1,703,945-byte allowance. These are
local observations on the test inputs.
