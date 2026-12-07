# Segment metadata count reliability

The nested-index fixture's count assertion failed on otherwise passing full
local gates for PRs #1703 and #1707: zero rather than 30 deep documents, then
zero rather than 18 nested documents. Each passed its existing native retry.
The failed processes did not retain their segment files, so their exact bytes
cannot be attributed retrospectively.

## Reproduced counterexample

The old helper tries candidates from zero through 255 and searches the entire
`.si` file for `[0, 0, 0, candidate, 0, 0, 0, 255]`. It does not distinguish
the count field from unrelated bytes. One hundred normal and 100 instrumented
isolated repetitions passed. A subsequent unchanged, instrumented 1000-iteration
probe failed at iteration 28, with retries disabled. These samples do not
estimate a failure rate or prove that concurrent tests cause the failure.

A disposable diagnostic that printed a segment only when the helper returned
zero reproduced the failure at iteration 103. The captured 495-byte file had
30 documents at offset 70 and a valid CRC of `ff90ef15`. Its footer begins at
offset 479 and contains the zero-candidate pattern at offset 484. The correct
30-candidate pattern is at offset 67, but candidate zero is tried first. Native
metadata layout and an independent CRC calculation confirmed the counterexample.
The captured file's SHA256 is
`5fa3727149018a8ebc17b4a05377bc5236a72219f818f4808ea8d9ed91589368`.
All diagnostic source edits were restored.

## Fix and deterministic regression

Read the segment id using the native index-header reader, then parse the whole
`.si` with the existing `SegmentInfo` parser. The parser verifies the format
and checksum; the helper converts its non-negative `doc_count` with a checked
conversion. It still sums every `.si` file. No fixture generation, flat/nested/
deep count, field-name, doc-values-generation or nested-term assertion changes.

The regression uses the real metadata serializer with fixed input: zero id,
version 10.4.0, 30 documents and diagnostic `nonce=57`. This produces a small
valid file whose CRC begins with `ff` and whose footer contains the misleading
zero pattern. The test explicitly checks both checksum validity and that footer
precondition before calling the count helper. No clock, host diagnostics,
random input, captured binary fixture or runtime nonce search is needed. A
format change that removes the precondition fails visibly.

Through the real nextest caller, the regression failed with the old helper
(exit 100, zero versus 30), then passed after the fix. A separately planted
fixture regression emitted the six parent documents without their children.
The original nested-index test caught it with both helpers (exit 100, six
versus 18). Both source files were restored and verified before qualification.
All 21 package tests passed afterward. A no-retry stress run then passed 1000
iterations of both the original nested case and the new regression: 2000
successful test executions in a 13.453-second nextest span.

## Commands and limits

```bash
python3 scripts/dev-check.py --quick -p oss-testkit --filter index::tests
cargo nextest run --locked --all-features -p oss-testkit --no-tests fail \
  --test-threads 1 --retries 0 --stress-count 1000 \
  -E 'test(a_checksum_that_contains_a_zero_count) or test(a_nested_index_is_a_block)'
```

The contributor command passed selected lint and 11 index-module tests with
10 unselected cases. It is feedback, not qualification. The normal full local
gate, hosted capability assertions and independent review still apply to the
final relevant revision; no previous green verdict or coverage profile is reused.

Observed on 2026-12-05, current-main base
`8eb42a39c03960d131a27718215c169fff0461ac`, Linux x86-64 with a four-CPU quota,
16 GiB memory, Rust 1.97.1 and nextest 0.9.152. Dependencies and toolchain caches
were warm; debug info was disabled, test symbols stripped and incremental
compilation off. The earlier instrumented probes used cargo-llvm-cov 0.9.3;
diagnostic profiles were separate from qualification output. These emulator/
shared-Cloud observations are provisional. Partial failing stress runs and
completed positive runs have different scopes, so their walls are not a
before/after speed comparison. The benefit is removing a demonstrated false
failure, not a measured speedup of correct test execution. No failure-frequency,
full-suite, cold-setup or cross-platform improvement is claimed.

No production code, timeout, retry policy, test selection, mutation scope,
coverage floor, budget, runner capability or required gate changes.
