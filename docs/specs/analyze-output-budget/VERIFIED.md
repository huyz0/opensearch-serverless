# Verification

Focused evidence on main `011fccdd` plus this working tree; the associated PR
records the exact committed head and complete gate/hosted/review qualification.
This fix contains no new analyzer exposure.

- AC-1: `escaped_size_matches_the_writer_for_controls_quotes_and_utf8` passed
  all ASCII bytes, quotes/backslashes, short control escapes and supplementary
  UTF-8 against the existing JSON writer's serialized length.
- AC-2: `exact_capacity_is_admitted_and_one_byte_below_refuses_before_growth`,
  `growth_is_geometric_and_sufficient_for_each_append` and
  `overflow_is_refused_before_allocating_or_changing_the_text` passed. They
  assert preserved content/capacity on refusal, reservation release, no hidden
  append growth and cumulative charges at most twice the final capacity.
- AC-3: `cold_and_warm_english_http_setup_fit_the_fixed_reservation` includes
  the streamed keyword-array regression in `escaped_output::check`. Before the
  fix it failed with measured peak **7,042,974 bytes** versus **2,651,184**
  reserved. After the fix, peak **8,275,875** is below **15,404,616** reserved.
  Two full streamed response digests/lengths match the provisional independent
  keyword oracle. The new adequate-capacity fixture uses a 24 MiB request pool
  within a 40 MiB total; existing fixtures retain their limits. The 4 MiB pool
  returns 429 and subsequently serves standard analysis. The initial new
  fixture setup requested 40 MiB of pools within 32 MiB total and was corrected
  before the substantive red/green measurements; no production limit changed.
- AC-4: `unknown_analyzers_and_unsupported_keys_are_refused` passed; the focused
  run passed 19 tests: the four output units, eight analyze
  HTTP cases, six existing English/pin HTTP cases and the allocator case.
  `unknown_analyzers_and_unsupported_keys_are_refused` and
  `native_english_keeps_valid_extension_pins_distinct_and_never_substitutes_their_tokens`
  passed with the unchanged behavior.
  The keyword regression also asserts zero store operations/bytes. Existing
  English large-input peak **791,374** is below **1,288,635** charged bytes.

Command: `LLVM_PROFILE_FILE_NAME='coverage-%b-%4m.profraw' cargo llvm-cov nextest
--workspace --all-features --lib --test it --test english_analyze --test
english_analyze_memory -E 'package(oss-node) & (test(output::tests) |
test(analyze::) | binary(english_analyze) | binary(english_analyze_memory))'
--test-threads 4 --success-output immediate --no-report`: 19 passed, 1,539
filtered out, 3.000 s execution. This is focused feedback, not full gate
qualification. No prior raw coverage profiles or verdicts were reused.

Linux x86-64 Cloud, 4 CPU/16 GiB, Rust 1.97.1, nextest 0.9.152 and
cargo-llvm-cov 0.9.3. Debug info disabled, test symbols stripped, incremental
compilation off, three compiler jobs and configured x86-64-v3 flags. The
documented coverage-file pooling opt-in was independently checked on this host:
default and pooled 16-test `oss-types` runs produced identical complete JSON.

The analyzer-exposure prototype `23fc2c4f` is preserved separately. Its required
gate was interrupted for this blocking review finding: 5,787 passed, four
SIGINT-cancelled, 4,306 not run and 104 skipped. No push occurred and no full
gate success is claimed for that head. Its earlier preliminary bounds review
was superseded by the concrete escaped-output counterexample. This independent
fix requires fresh complete qualification before that feature proceeds.

These are provisional allocator/emulator observations, not production S3 or
cross-platform performance measurements. All budgets and qualification floors
remain unchanged. New analyzer exposure and unrelated lexical API gaps are
outside this prerequisite fix.
