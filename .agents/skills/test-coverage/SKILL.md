---
name: test-coverage
description: "WHAT: Focused edit feedback, regression evidence, tests and coverage floors. USE WHEN: editing code or tests, choosing test commands, investigating slow tests, adding an S3 interaction, or before declaring a change done."
---

# Tests and coverage

The testing rules, once (emulators only, the 95% floor, never weaken a threshold): [principles.md, Testing](../../../docs/principles.md#testing).

## Procedure

- **During edits:** follow [the local edit loop](../../../docs/ci.md#local-edit-loop). Inspect `python3 scripts/dev-check.py --plan`, then run affected crates, or explicitly select the regression's package and target (`--quick` for lint/tests only during known edits). Use a warm workspace with unchanged toolchain, features and profiles. Focused green is feedback, never qualification.
- **See it fail first:** write the test, break the code or run it before the fix, watch it go red, then make it pass.
- **Broaden:** shared inputs, fixtures, dependencies, features, unknown paths or uncertain regression scope require affected dependents or the workspace. Explicit package/target/filter choices are your responsibility; the script cannot infer the right oracle.
- **Finish:** follow the `git-workflow` skill on the final relevant revision. Let the normal pre-push hook run the full local gate when pushing; the edit loop does not invoke it. Record revision/dirty state, commands, environment/capabilities, scope, failures and timing as described in [CI evidence](../../../docs/ci.md#local-edit-loop), then obtain required hosted checks and independent reviews.
- **Investigate cost:** retain the gate log and use `python3 scripts/test-timings.py target/gate.log`. Separate compile/link, test wall time, test CPU, observation windows, retries and hosted queue before changing a test. Retain real multi-node, persistence, failure, cold-path and request/byte-budget evidence. See [the measured candidate ranking](../../../docs/test-feedback-measurements.md).
- **Reuse:** Cargo may validate its own build artifacts; no script here reuses a prior green verdict. Missing or stale head/tree, workflow, toolchain, dependency, feature or runner-capability evidence cannot qualify a new revision.
- **Assert properties, not implementation:** the invariant a caller relies on, the request counts, the bytes, not "the loop ran four times".
- **RustFS only for S3-compatibility checks.** Perf, scale and lifecycle tests run on the emulator or the fs store behind `BlobStore`, which meter requests the same way. A test that reads `RUSTFS_BIN` is listed with a category in `scripts/rustfs-scope.txt`.
- **Property tests** (`proptest`) for anything with an encode/decode or merge law.
- **Unit tests** in `#[cfg(test)] mod tests` for boundaries and errors: truncated input, bad header, zero, one, many, the limit and one past it.
- **No coverage theatre:** a test that calls code without asserting its result is deleted, not counted.
- **Read the per-file view** in the completed gate log, not only the total. `scripts/coverage.sh --summary-only` starts another test/coverage run; it is not report-only inspection. A slow test (over a second) gets `#[ignore = "slow"]` and runs nightly.

## Enforced by

- `scripts/coverage.sh --fail-under-lines 95` in `scripts/gate.sh` and nightly.
- `scripts/mutants.sh`: the PR's changed lines in CI (budgeted shard), the whole diff locally, everything nightly. A surviving mutant is a weak test.
- `scripts/check-test-endpoints.py` (no real AWS endpoints).
- `scripts/check-rustfs-scope.py` (every `RUSTFS_BIN` user is listed with a reason).
- Not mechanical: whether a test fails for the bug it names. Review.
