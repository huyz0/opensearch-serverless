# 0226: Rust 1.101.0, and sccache for CI and local builds

**Status:** Accepted after independent review, 2026-12-28. Two subagent reviews, each given the diff and the options, not a conclusion, both chose the same CI design (sccache written by main, read by PRs, beside rust-cache), the user-level wrapper, and found every lint rewrite equivalent. Their corrections are in the text: what is cached, the wrapper off for the mutants and torch-worker steps, a pinned sccache version, and a bootstrap edit that cannot break an existing Cargo config.

## Context

The toolchain was pinned at 1.97.1 (July 2026); the latest stable is 1.101.0 (22 Dec 2026). `rust-toolchain.toml` is a high-risk path: a compiler bump changes every artifact and brings new clippy lints.

CI's queue slots are the scarce resource (docs/ci.md), so minutes a job holds a slot matter. `Swatinem/rust-cache` restores the dependencies' build, but it strips the workspace crates before saving, and a fresh checkout's mtimes would dirty them anyway, so every PR run compiles all 40 workspace crates again, and the role-by-role `cargo check` loop compiles `oss-node`'s tree seven more times. A Cargo.lock change misses rust-cache's key and compiles every dependency from scratch. A cold `cargo test --no-run --all-features --workspace` on a 4-core sandbox took 737 s on 1.97.1 (one run, provisional, sandbox; the owner asked not to spend more time measuring).

Locally, each target directory (the coverage build, a `cargo mutants` copy of the tree, another worktree) compiles every dependency again.

## Decision

1. **Toolchain 1.101.0**, exact pin as before; `rust-version` 1.101 in the manifests. The new lints are fixed, not allowed: `chunks_exact(N)` with a constant becomes `as_chunks::<N>()` (no `try_from` of a slice that cannot fail), atomic `fetch_update` becomes `try_update`, redundant `#[must_use]` on `Box`-returning functions goes. lucene-rust stays on its own pin; a newer compiler builds it as a git dependency with its lints capped.
2. **sccache in `ci.yml`**, on the GitHub Actions cache (`mozilla-actions/sccache-action` with sccache pinned at v0.23.0, `SCCACHE_GHA_ENABLED`, `RUSTC_WRAPPER=sccache`, `SCCACHE_IGNORE_SERVER_IO_ERROR=1`), after rust-cache, which stays: a library none of whose inputs changed comes back from sccache, workspace libraries included. Only `main` writes (`SCCACHE_GHA_RW_MODE=READ_ONLY` elsewhere), as with rust-cache, so PR branches cannot evict entries. The mutants and torch-worker steps set an empty wrapper, since every compile there misses; Cargo does not fingerprint the wrapper, so turning it off rebuilds nothing (checked: a crate built with the wrapper stayed `Fresh` without it). The nightly is left as it is: its profiles differ from the PR job's, so it would only add entries to the shared 10 GB cache.
3. **sccache locally through `scripts/bootstrap.sh`**: it installs sccache (local disk backend only) and sets it as `build.rustc-wrapper` in the user's Cargo config (`scripts/lib/cargo-wrapper.py`), not the repo's, unless a wrapper or a non-table `build` key is already set there or in the environment; `--no-sccache` skips it. A machine without sccache still builds the repo. The wrapper applies to every project of that user.

## Consequences

- Easier: a PR's role-by-role checks, clippy and test builds take the libraries of crates it did not touch (nor their dependencies) from the cache; a Cargo.lock change reuses the dependencies main compiled through sccache since its last lock change.
- Not cached: anything that links (test harnesses, `bin`, proc-macro crates), build script runs, and incremental compiles (workspace crates in a local dev build). Locally the cache key includes the directory, so another worktree or a copy of the tree reuses only crates.io and git dependencies.
- Costs: a miss pays an extra `rustc --emit=dep-info` pass and a cache lookup. sccache entries share the 10 GB Actions cache with rust-cache; GitHub evicts the least recently used, likelier the nightly's entries than the main one every PR reads. The local cache takes up to 10 GiB.
- Rolling back is removing two CI steps and the user's `rustc-wrapper` line.

## Rejected

- `cache-workspace-crates: true` on rust-cache: cargo fingerprints path crates by mtime, and a checkout sets every mtime to now, so the restored artifacts are rebuilt anyway.
- `rustc-wrapper` in the repo's `.cargo/config.toml`: every build fails on a machine without sccache.
- Measuring before switching: the owner asked to ship it and watch the weekly CI report (`ci-report.yml`) instead.
