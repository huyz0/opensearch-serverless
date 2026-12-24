# No-stock test run

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), "Not built, not reachable, and tested that way": a serverless cluster behaves exactly as it does today, request for request. Every test run today builds `--all-features` (`scripts/coverage.sh`, `scripts/mutants.sh`, CI's nextest), so once the `stock` feature exists, code behind `cfg(not(feature = "stock"))` would ship tested by none of them.

## Change

- `crates/node/Cargo.toml` gains the feature `stock = []`, off by default. Nothing reads it yet: `check-mode-branches.py` refuses `cfg(feature = "stock")` until the node profile and engine registry name their files in its allowed list.
- `scripts/no-stock-tests.py` runs `cargo test -p oss-node --no-default-features` with every other oss-node feature on, read from `cargo metadata`, so a new feature joins the run without an edit. It is limited to:
  - every `enforced` row of `docs/request-budgets.md` whose gate is an oss-node test, found by `check-budgets.py`'s own parser. These are the request-count and round-trip depth gates, the idle-hour rows among them, and a new row joins without an edit.
  - four whole test targets that are not table rows: `virtual_idle` (the idle week), `bucket_cost`, `bucket_takeover_cost` and `commit_cost`.
  
  It refuses to start if any chosen feature, or a workspace crate depending on oss-node, turns `stock` on. It then requires every named gate to have run and passed in its own test binary and module, so a gate hidden by a `cfg`, renamed, or matched by no filter fails the step. It runs its own self-test first. `--plan` prints the commands.
- `check-mode-branches.py` refuses `feature = "stock"` in any form, not only `cfg(feature = "stock")`: `cfg(not(...))`, `cfg(all(...))` and `cfg_attr` were let through. Agreed with the stock-mode thread, which owns the file and adds the profile and registry files to its allowed list when they exist.
- `scripts/gate.sh` runs it as a step before the coverage step. CI runs it after the affected-crate tests when oss-node is affected.

Why every feature but `stock`, not only `reader,writer,coordinator`: the plugin, extension and edge features have budget gates of their own (`extension_upload`, `plugin_state`), and with `stock` empty the dependencies oss-node enables are the ones `--all-features` of oss-node enables, so fewer of them rebuild than with a narrower set. A workspace-wide `--all-features` run can still turn on more features of a dependency, so some rebuild.

Not changed: any shipping code, request, setting or default; the `--all-features` runs, which keep the coverage floor over the stock code when it lands.

## Acceptance criteria

- AC-1: `cargo metadata` lists `stock` among oss-node's features, and `default` does not include it.
- AC-2: `scripts/no-stock-tests.py` passes on main's tree, running every oss-node gate of `docs/request-budgets.md` and the four whole targets, built without `stock`; each named gate is reported run and passed.
- AC-3: the script's self-test refuses a gate in no test target, a failed gate, a gate that never ran, a gate that ran in another binary or another module, a whole target that ran nothing, and a feature that turns `stock` on; it accepts a clean run, a coloured `Running` header and a Windows path, and the right selection from a made-up table.
- AC-4: a planted extra object-store request behind `cfg(not(feature = "stock"))` on the reader's search path fails the step, while `cargo test --all-features` of the same gate passes.
- AC-5: `scripts/gate.sh` and `.github/workflows/ci.yml` each run the script, and `docs/mechanical-gates.md` has its row.
- AC-6: `check-mode-branches.py` fails on a planted `#[cfg(not(feature = "stock"))]` in a shipping file, as it does on `#[cfg(feature = "stock")]`.

## Test plan

- AC-1: `cargo metadata --no-deps --format-version 1`.
- AC-2: `scripts/no-stock-tests.py`, run in full.
- AC-3: `scripts/no-stock-tests.py --self-test`, run first by every run.
- AC-4: run by hand: plant one extra `get` before the search in `oss_node::search`, behind `#[cfg(not(feature = "stock"))]`, then run the step and the all-features gate; revert.
- AC-5: read the diff; `scripts/dev-feedback-test.py` pins the gate's sequence with the new step in it.
- AC-6: a planted case in `scripts/selftest-checks.py`.

## S3 request budget

Unchanged. No shipping code changes.

## Switch

None: a build feature that is off by default and empty, and a test step.

## Risks

- **Build time.** The step builds oss-node's test binaries once more. In CI the dependencies come from the all-features build's cache; locally it is the gate's longest step after coverage. Measured in VERIFIED.md.
- **Substring filters.** libtest matches the gate names as substrings, so a test whose name contains a gate's name runs too. That only adds tests.
- **Two guards, one gap each.** The tree check refuses any `feature = "stock"` until the profile exists; once files are allowed, a request they add behind `cfg(not(feature = "stock"))` is caught only by this step, and one behind `cfg(feature = "stock")` only by the all-features runs.
- **CI skips the step when only its inputs change.** `scripts/ci-changes.py` counts an edit to `scripts/` or a Markdown table as no Rust change, so a change to this script or to `docs/request-budgets.md` alone runs it only in the local gate (`scripts/gate.sh`, the pre-push hook).
