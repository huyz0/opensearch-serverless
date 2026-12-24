# No-stock test run: verified

2026-12-24, on the branch of this change, in a 4-core sandbox.

- AC-1: `cargo metadata --no-deps --format-version 1` lists stock among oss-node's features, and its default is reader alone.
- AC-2: `scripts/no-stock-tests.py` passed from a cold target directory in 591 s: 119 gates in 38 targets (120 once gates are told apart by module: one function name is two gates in two modules) and the 4 whole targets, 126 tests run and passed, 0 failed, built with `coordinator,edge,extensions,kubernetes,plugins-grpc,plugins-native,reader,writer`.
- AC-2 (after the review fixes): inside `scripts/gate.sh --no-coverage`, which passed in 850 s, the step ran 120 gates and the 4 whole targets in 226 s with the dependencies already built by the gate's earlier steps.
- AC-3: `scripts/no-stock-tests.py --self-test` (11 cases), also run first by every run.
- AC-4: planted `#[cfg(not(feature = "stock"))] let _ = oss_blob::BlobStore::head(self.store.store(), "planted");` at the cold open in `crates/node/src/search_open.rs`. Without stock, `a_cold_search_then_a_warm_one` failed with `search.cold.requests regressed: measured 4, budget 3`, naming `head planted`; with `--all-features` the same gate passed. Reverted.
- AC-5: `scripts/gate.sh` step "request-count, idle and depth tests without the stock feature", CI step of the same name; `scripts/dev-feedback-test.py` (its gate sequence test); row `no-stock-tests.py` in docs/mechanical-gates.md.
- AC-6: `scripts/selftest-checks.py` case "serverless-only code that a stock build leaves out"; the plant above was also refused by `scripts/check-mode-branches.py` (`crates/node/src/search_open.rs:112`).
