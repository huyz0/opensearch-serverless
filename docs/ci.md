# CI: fast and free

AI writes code faster than a shared, free CI can build it, so CI is designed around scarcity. Research basis: [Fast, low-cost CI for an AI-built public Rust repo](https://claude.ai/artifact/1LrX2LhkZaeKeFBmFxhdX8) (2026-11-14).

## The constraints

- Standard GitHub runners are free and unlimited in minutes on a public repo, but the owner's account gets **20 concurrent jobs shared across all of their repos**. lucene-rust has measured 50 to 80 minute queue waits. Queue time, not minutes, is the scarce resource.
- `ubuntu-latest` is 4 CPU and 16 GB. The Actions cache is 10 GB per repo, evicted after 7 days unused.
- No self-hosted runners: on a public repo any fork's PR could run code on them.

## Principles, in priority order

1. **The local gate is the real CI.** `scripts/gate.sh` runs on every `git push` (pre-push hook) and before calling work done. GitHub confirms; it does not discover. Where the coverage tooling cannot build, `scripts/gate.sh --no-coverage` runs every step but the tests and coverage, which are the steps CI reaches last.
2. **One job per PR push, the only required check (`ci`).** It skips inside its steps instead of fanning out into jobs. No matrix on PRs.
3. **Path-aware.** `scripts/ci-changes.py` decides: docs, scripts and skills run only the tree checks (seconds, no build); a Rust change builds and tests the changed crates and their dependents; `Cargo.lock`, the toolchain, the root manifest, `.cargo/` or CI files run everything. An unrecognised path runs everything.
4. **Cancel superseded runs; skip drafts.** A newer push to a PR, or a newer commit on main (which holds every earlier one) replaces the main run still waiting to start, never one that is running, so a burst of merges still ends in a finished run; the nightly is never cancelled. Label changes and description edits start no `ci` run, since the code checks read neither. A description edit is checked by `pr-text.yml` (`scripts/pr-text.sh` and `check-pr.py`, the same check the `ci` job runs on each push) under its own check name, `pr text`, so it never cancels the run checking the code nor stands in for it; until 31 Dec an edit ran `ci` in a text-only mode that had to wait for the code run's verdict, and on a Mergify batch draft such a run would post its `ci` and `queue-ok` over the code run's.
5. **The PR job stays under 10 minutes.** Mutation testing on a PR is budgeted: at most 40 of the diff's mutants, one shard chosen from the head commit (`scripts/mutants-plan.py`), within 7 minutes, in place on the tree the tests step built (`MUTANTS_IN_PLACE`). Test processes, and so each mutant's, run under `scripts/memcap-runner.sh` (a 3 GiB cap on writable memory, `MEMCAP_KIB`): a mutated loop bound that pushes into a Vec until memory is gone fails its own test instead of killing the runner ("The runner has received a shutdown signal"). A missed mutant fails; a mutant that only times out counts as caught (the tests did not pass) and running out of time only warns, after printing how many of the diff's mutants it tested (`mutants: tested N of M`). A large change runs `scripts/mutants.sh` (every mutant in the diff) locally and names the result in the PR's Evidence; the nightly sweep tests everything. A test that takes over a second goes to the slow tier: mark it `#[ignore = "slow"]` and `scripts/slow-tests.sh` runs it nightly (it reads the exact test names from the tree and runs only those, so a hand-run test in the same binary stays out; a file holding a slow test may hold no other ignored one, since a measurement or a test needing a Java node is run by hand).
6. **Nightly on main, at most 4 parallel jobs:** coverage at 95% (`scripts/coverage-lane.sh`: every test runs with no stop at the first failure, then a report always follows, so a failing test still leaves a number; the lane fails under 95% workspace lines or when a crate is more than half a point under its floor in `scripts/coverage-floors.tsv`, which only rises, through `scripts/coverage-floors.py --raise`; the lcov is kept 7 days as an artifact; `coverage.yml` runs the same lane on main twice more a day, because from 25 to 30 Dec the lane died before reporting and lines slid from 95.25% to 94.16% unseen; the merge queue measures no coverage, since an instrumented build misses every cache entry and its tests need a quarter of the threads), one 336th-slice of the mutation sweep per lane, dealt round-robin so each slice mixes cheap and costly crates, eight lanes a night run four at a time, so every mutant is tested every 42 nights (the workspace has about 35,000; a lane tests about 120 in its 2 h, so a 160th-slice of 228 left its second half untested every night; a seven-night cycle would need about 40 lanes, five times the runner hours), the slow tier, arm64 clippy, and 10 minutes per chunkjson fuzz target. Mutants run their tests under nextest where it is installed (`scripts/mutants.sh`; the nightly lanes install it): on `oss-node` a mutant's test step took 28 s instead of 46 s, with the same 4 missed and 5 caught on the same nine mutants; doctests are left to the PR's tests step. A lane's unmutated baseline retries a failing test twice (`MUTANTS_BASELINE=run`): one flaky test among the workspace's 7,700 left two of eight lanes with nothing tested on each of the nightlies of 30 Nov and 1 Dec; a mutant's own tests are not retried. A lane's missed mutants are listed in the `nightly: mutants` issue and do not fail it (the owner's choice, 28 Dec): the workspace had an estimated 2,000 gaps, so failing on them kept every night red; a tree that does not build, a failing baseline or any other error still fails the lane. Later: the Java differential suites. A red job opens or updates an issue titled `nightly: <job>`.
7. **Cache written only by main and nightly** (`save-if` on main), so PR branches cannot evict it. The cache key also hashes the root `Cargo.toml`'s `[profile]` tables (`key:` in ci.yml), because the action's own key leaves them out: a `[profile]` change once hit the old cache exactly, rebuilt the engine crates in every run (tests step 9 minutes instead of 4) and never saved the new build. It hashes those tables only: hashing the whole root manifest made each new workspace crate a cold build of every dependency, since the action restores only within the same key (main's test build took 13.7 minutes cold against 6.7 to 9.6 warm, run 52285705710 against 52266301610 and 52254148984). `Cargo.lock` is committed and every build uses `--locked`; lucene-rust is pinned by commit.
8. **Tests run 16 at a time on 4 cores** (`test-threads` in `.config/nextest.toml`). Most slow tests wait on a timer, a lease TTL or an idle window and use little CPU, so a thread per core left the cores idle: `oss-node` (1,550 tests, 4 cores) took 158 s at 4 threads, 80 s at 8 and 58 s at 16 for the same 96 s of CPU, and the whole workspace (5,582 tests, memory cap on) passed in 115 s against 251 s on CI. A mutant's tests use the same setting, so a mutant no test catches costs about a third as much. The QUIC tests (`oss-edge`'s `h3*` binaries) are a nextest test group of two: at 16 at once, `h3_idle` timed out connecting on CI. Two `oss-node` tests that time one measurement against another (`commit_cost`, `extension_item_cap`) run with the whole pool to themselves (`threads-required`), because other tests' load between their two measurements failed them on CI.  `commit_cost`'s process also gets a 6 GiB memory cap, since its cluster of about 1,050 threads peaked at 2.8 of the 3 GiB (SIGABRT on CI, run 48211800821).
9. **Lean builds:** `CARGO_INCREMENTAL=0`, no debug info in tests, `--locked`, only the features a step needs, and one integration-test binary per crate (`tests/it/main.rs` with modules), because each extra binary is a separate link. Workspace libraries come from sccache's Actions cache when none of their inputs changed (rust-cache keeps only the dependencies' build); test harnesses, bins and proc-macros link and always compile. Main writes that cache and a PR only reads it, like rust-cache; the mutants and torch-worker steps turn the wrapper off, since every one of their compiles would miss ([ADR 0226](adr/0226-rust-1-101-and-sccache-for-builds.md)).
10. **Every job has `timeout-minutes`**. The CI job allows 50 minutes for a cold build, the EBS fleet tests and cleanup. The PR mutation step keeps its own 7-minute cap. Nextest kills a hung test after 10 minutes.
11. **If 20 slots are not enough:** move the repo to a free GitHub organisation for its own pool (unverified), then a third-party free tier. Never self-hosted.
12. **Measure:** `ci-report.yml` writes a weekly summary of queue wait, minutes per run and the slowest jobs (`scripts/ci-report.py`).

## Slow tier selection

`scripts/slow-tests.sh` runs only the exact test names marked `#[ignore = "slow"]`, grouped by package and integration-test target; `--list` prints all three. Standalone test files and modules under `tests/<target>/` are supported. Each selected name must appear in the target's compiled `--ignored --list`, so an unsupported layout or a stale name fails instead of running nothing. A hand-run test in the same binary (`OSS_XSTORE`, `OSS_EXPORT_PROOF_DIR`, the tenant sweep) is never run: passing a whole binary to `--ignored` ran three of them every night. Every failing target is reported.

## Local edit loop

Start with `scripts/bootstrap.sh --no-gate` on a fresh checkout. The optional edit runner needs `cargo install cargo-nextest --locked` once; the required gate retains its existing runner selection. Use Python 3.9+ (`python3`, or `python` where that is the working interpreter).

```bash
python3 scripts/dev-check.py --plan
python3 scripts/dev-check.py
```

The script runs tree checks and formatting, then all-feature lint, nextest and doctests for the changed crates and their dependents using the same classifier as hosted CI. Selection includes the branch diff from the merge base of `origin/main`, the index, working tree, deletions and untracked nonignored files. Root/shared configuration and unrecognized inputs select the workspace. A missing base or an empty diff also selects the workspace. Refresh the base with `git fetch origin main`; `--base REF` selects another comparison. Plan output lists the actual commands without running checks.

For a known regression, first use the package and test entry point that compiles it. For example:

```bash
python3 scripts/dev-check.py -p oss-doc
python3 scripts/dev-check.py -p oss-doc --quick
python3 scripts/dev-check.py -p oss-node --test server --filter security_authz --quick
```

Explicit packages narrow feedback; they do not automatically add dependents. A target requires exactly one explicit package. A filter requires an explicit package and matches a test-name substring; an empty test selection fails. Target/filter runs omit doctests. Lint covers every target of the selected packages. `--quick` requires explicit packages and omits tree checks and workspace formatting while retaining the identical selected lint/test commands; its banner states the omitted checks. Use it for repeated known code edits, then broaden before qualification. Without it, tree checks and formatting still run. No command in this loop invokes coverage, mutations, the full gate or a GitHub run. A docs/scripts-only automatic selection ends after tree checks and formatting.

Choose scope in this order:

1. During edits, reproduce the bug through its real entry point. Observe the intended failing assertion before the fix (or with a planted regression), then run the same command after it.
2. Use the focused package/target while editing a known leaf behavior. Broaden to affected crates and dependents after shared code, fixture or feature changes. Use the workspace when dependencies, shared inputs or the scope are uncertain. An explicit narrow command cannot prove its own relevance.
3. On the final relevant revision, follow the [git-workflow skill](../.agents/skills/git-workflow/SKILL.md). The required full local gate, hosted checks, mutation scope and independent reviews still apply. When pushing, let the existing pre-push hook supply the full gate; the edit loop adds no second qualification. A focused green run proves only that its selected assertions and lint passed, not coverage, each-role builds, demand-paging capability, S3 budgets outside its scope or review acceptance.

Preserve a warm workspace across edits. Cargo validates incremental/artifact reuse against its own inputs. Keep target directory, profiles, features, flags and toolchain consistent between comparisons; changing them can require rebuilding. Cargo unifies features within an invocation, so changing the selected packages can rebuild dependencies even with `--all-features`. The edit script sets no cache/profile overrides, so it works with the contributor's existing Cargo setup. A cold checkout still pays for downloads, dependency compilation and linking; a narrow test-name filter alone does not reduce the binaries Cargo must build. `--test` selects an integration-test binary when that is the correct entry point. This change introduces no green-evidence cache, new cache keys or skip path. Missing or stale revision/tree, workflow, dependency/toolchain, features or runner capability evidence is never a sign-off.

The full gate prints elapsed wall seconds per phase and the total, including a failed phase with its original exit status. Cargo's `Finished` lines report build time; nextest reports execution time. Retain logs to distinguish them:

```bash
mkdir -p target
set -o pipefail
scripts/gate.sh 2>&1 | tee target/gate.log
python3 scripts/test-timings.py target/gate.log
```

When a push will supply qualification, retain `git push` output with the same `pipefail`/`tee` pattern instead of running a second gate first. A failed or partial log remains useful diagnostic evidence. The timing report never supplies a gate verdict. Per-test times are overlapping process wall durations, not CPU; use the shell's `time` around a command for aggregate user/system CPU and elapsed time. Build-only comparisons can use `cargo nextest run --no-run --locked --all-features --workspace --timings`, repeated with identical inputs, followed by the same run without `--no-run` for execution. Do not clean a shared workspace to manufacture a cold sample; use an isolated checkout/target and state which caches were populated.

Read the per-file coverage table from the completed gate log. `scripts/coverage.sh --summary-only` starts a fresh test run; invoking it just to inspect that table repeats qualification.

On a constrained Linux host, nextest's one-process-per-test coverage files can themselves exhaust disk. With cargo-llvm-cov 0.9.3 and verified ELF build IDs, the opt-in `LLVM_PROFILE_FILE_NAME='coverage-%b-%4m.profraw' scripts/gate.sh` uses LLVM's [build-ID keyed online merge pool](https://clang.llvm.org/docs/SourceBasedCodeCoverage.html#running-the-instrumented-program). It changes only the raw-data sink, not tests or the coverage floor. Validate tool support, binary IDs and identical per-file coverage on a small concurrent sample first; the [measured probe](test-feedback-measurements.md) records this check. Leave the existing profile layout on unverified platforms/linkers. Keep cargo-llvm-cov's normal cleanup: pooled profiles from an earlier revision are not evidence for a new run. No default is changed here, and this is not reuse of a prior verdict.

Record the exact head and dirty changes (the commands print head/dirty state), base, commands and package/target/filter; toolchain, OS/CPU/memory, flags/profiles/target directory, cache state, runner capability assertions, sample count, elapsed/build/test/CPU timings, counts/skips and failures/retries. For hosted evidence, link the run/attempt and distinguish job-created-to-job-started queue, step duration, test execution, mutation qualification and PR-open-to-merge/review latency. Never describe process wall sums as CPU or infer a queue from workflow-start timestamps alone. Keep failed attempts alongside successful samples. [Measurements and next candidates](test-feedback-measurements.md) show the first investigation and its limits.

## What runs where

| Where | When | What |
|---|---|---|
| pre-commit hook | every commit | fmt, the tree checks, commit message (seconds) |
| pre-push hook | every push | the whole gate: clippy, tests, coverage, docs |
| `ci.yml` | each PR push, the merge queue, main; every 2 h on main (cache refresh, when main moved) | PR text and risk, commit messages, tree checks; for Rust changes fmt, clippy, docs, tests of affected crates, mutants on changed lines |
| `coverage.yml` | 11:17 and 19:17 UTC, when a crate changed since the last measured commit | the nightly's coverage lane on main; a red run opens or comments on the `coverage` issue with the PRs merged since that commit |
| `nightly.yml` | 03:17 UTC | coverage, mutants (8 lanes, four at a time, one 336th each, round-robin), slow tests, arm64 clippy, chunkjson fuzzing |
| `docs-site.yml` | a PR or main push that changes docs, `AGENTS.md`, the skills, the site generator or a settings or boot-config file | generates the mdBook source and builds the site, so a change that breaks it fails its PR; the built site is kept 7 days as an artifact ([building the site](site/building.md)) |
| `ci-report.yml` | Mondays | cost and queue report |
| `pr-text.yml` | a PR description or title edit | removes the tool-appended Claude Code footer and checks the title, description and risk routing (`pr text`; a failed one keeps the PR out of the merge queue) |
| `strip-comment-footer.yml` | a PR or issue comment, review or review comment posted or edited | removes the tool-appended Claude Code footer with its own token, as `ci.yml` does for PR bodies (`strip-pr-footer.py`, run from the default branch) |

## Merge queue

The queue is Mergify ([`.mergify.yml`](../.mergify.yml)), as in lucene-rust.
A pull request enters it once its own `ci` run passed; Mergify then tests a
batch of up to 8 queued pull requests through a draft pull request from a
`mergify/merge-queue/*` branch (`main` plus one merge commit per pull
request, those of the batches ahead first), at most two batches at once.
`ci.yml` runs on that draft like on any pull request, with the pull-request-only
steps skipped (PR text, commit messages, torch worker, mutants), and its
`queue-ok` job, which exists only on a draft, is what the batch must pass. A
passed batch lands as one squash commit per pull request, its title and body
the commit message (passed explicitly, so GitHub adds no trailer). A failing
batch is split until the culprit leaves the queue.

- **Queue a pull request:** tick "Queue this pull request" in Mergify's comment
  on it. From a session, `scripts/mergify-queue.sh <n>...` ticks it: an
  `@mergifyio queue` comment written by a session arrives rewritten and Mergify
  never sees it. A person may comment `@mergifyio queue`.
- **A push to a queued pull request dequeues it;** after the push, queue it
  again (the box reads "Requeue").
- **No `labeled` or `edited` trigger on `ci`:** Mergify labels pull requests
  as they enter and leave the queue, and a run per label would cancel the one
  in flight and dequeue the pull request; it edits a draft's description as
  the batch moves, and a run per edit would post `ci` and `queue-ok` over the
  code run's. Description edits are checked by `pr-text.yml`, which skips
  drafts.
- **A replaced batch stops early:** when a pull request ahead fails or leaves,
  Mergify closes the draft and deletes its branch; a draft run whose branch is
  already gone when its job starts cancels itself. One already under way runs
  to its end.
- **The queue is the way in, not a lock:** the ruleset requires `ci`, but a
  person with write access can still merge a green pull request by hand. Such
  a commit's `main` run finds no batch that held it and runs everything.
- **Budgets on a batch:** a budget that each pull request passes alone can fail
  on the batch's combined change.
- **Setup** (admin, once): the Mergify app has access to the repository, the
  organisation is active on dashboard.mergify.com, and
  `scripts/merge-queue-setup.sh` sets the ruleset on `main`: `ci` required,
  the Mergify app exempt. `scripts/merge-queue-setup.sh --github` puts GitHub's
  own queue back (its ruleset adds the `merge_queue` rule, and a pull request is
  then enqueued with `gh api -X PUT repos/zeroio/opensearch-serverless/pulls/N/ccr/auto_merge -f merge_method=squash`);
  `ci.yml` still serves its `merge_group` runs.

### No commit checked twice

A pull request is checked on its branch, again in the queue, and once more on
`main` after it lands. `scripts/ci-tested.py` removes the repeats:

- **Queue run.** Each pull request's last passed run recorded the `main` it
  was merged with (a `tested on` notice). For each pull request of the draft
  (`ci-tested.py batch`), what moved under it is the `main` changes since that
  record plus the other pull requests in the draft; the queue run tests again
  only the crates that both the pull request and what moved under it reach,
  for every pull request, and their union (`ci-changes.py --retest-each`). A
  crate only one pull request reaches, with nothing under it moved, has the
  closure that pull request's own run tested; one no pull request reaches is
  as `main` had it, checked when its change went through the queue. The tree
  checks always run. With no record for any one pull request, a record on a
  `main` that is not an ancestor of the draft's parent, or a draft that is not
  a chain of one merge per pull request on `main`, every affected crate runs.
  GitHub's queue (`merge_group`) does the same with one pull request per entry
  (`ci-tested.py parent`, `--retest-after`).
- **Main push.** A batch run records the trees of its draft's merge commits (a
  `queue trees` notice): the last is the tree it tested, and each earlier one
  is `main` with the batch's first pull requests, the state Mergify's squash
  commits pass through as they land one by one. A `main` push whose tree a
  passed batch recorded (or, with GitHub's queue, whose commit a queue run
  passed) runs no test. It builds only when it changes what every build
  starts from (`Cargo.lock`, the toolchain, the root manifest, `.cargo/`, CI;
  the `full` set of `ci-changes.py`): then it builds the workspace's test
  binaries and runs fmt, clippy and rustdoc, to refresh the caches, which main
  alone writes; what it brought is read from the commit before the push, so
  a push of several commits counts them all. Otherwise it ends in about a
  minute, and a scheduled run of `ci.yml` every two hours (its job reports as
  `cache refresh`, never as `ci`, since it tests nothing) does that build on
  `main` when a Rust build input changed since the last passed refresh
  (`ci-tested.py refreshed`), once for all the commits since. A main run whose
  pending push was replaced by a newer one reads only the newer push, so a
  shared build input in the replaced one waits for the refresh.
  A main push built the caches itself until 31 Dec: about 9 of its 10
  minutes, for each batch that landed. Until a refresh, a pull request
  recompiles the crates changed on `main` since the last one.
  The earlier trees were not tested apart from the rest of their batch, as
  Mergify itself merges them on the batch's result; if a batch landed only in
  part (a pull request dequeued between two squashes), `main` stays on such a
  tree until the next batch lands on it. A commit that reached
  `main` any other way runs everything. Tests across the whole workspace still
  run nightly under coverage.

Both rest on every merged pull request having passed in a queue run that held
it, which Mergify's `merge_conditions` (`queue-ok`) and GitHub's `ALLGREEN`
grouping guarantee.

## Enforced by

- `scripts/ci-changes.py --self-test` (in the tree-checks step) pins the path classification.
- `scripts/ci-tested.py --self-test` pins how an earlier passed run is found: only a job whose last step passed, only a record for the same head, only a queue branch, only a Mergify draft branch of this repository, only a draft that is a chain of merges on `main`.
- The workflows themselves; changing one runs everything, so a broken workflow shows at once.
- Not mechanical: keeping the PR job under 10 minutes. Watch the weekly report.

The percolator cost tests explicitly exercise eager reads on every host and demand paging where `userfaultfd` is available. Their request budgets distinguish the cold open from the later search: eager mode’s zero search reads means those bytes were already fetched at open. The resident-page integration test exercises the documented HTTP fallback when the pager is unavailable; it checks actual evictions and refaults where the host supports them. Do not lower the demand-paging budget because a fallback host measured zero search requests.

The hosted test step sets `OSS_TEST_REQUIRE_DEMAND_PAGING=1`: paging-sensitive tests fail if that runner cannot provide `userfaultfd`, so a green hosted run proves their demand path was exercised. Local runs omit that test-only flag and still qualify eager fallback.
