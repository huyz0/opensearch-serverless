# Development setup: local and Claude cloud

Nothing needs Docker. Tests run against an in-process S3 emulator; RustFS as a plain binary is optional for wire-level runs.

## Any machine

```bash
scripts/bootstrap.sh
```

It installs what is missing (rustup, the toolchain pinned in `rust-toolchain.toml` with rustfmt, clippy and llvm-tools, `cargo-llvm-cov` and `sccache`), sets sccache as the rustc wrapper in the user's Cargo config (`$CARGO_HOME/config.toml`) unless a wrapper is already set, points git at `.githooks/`, and runs the gate. `--no-gate` installs only; `--no-sccache` leaves sccache out. The wrapper applies to every Rust project of that user, and sccache's local cache takes up to 10 GiB (`~/.cache/sccache` on Linux); to undo it, delete the `rustc-wrapper` line bootstrap names. sccache caches library compiles by the hash of their inputs, including the directory, so a return to an earlier branch reuses them, and another target directory, worktree or copy of the tree reuses its crates.io and git dependencies. Incremental compiles (workspace crates in a plain dev build) and anything that links are not cached.

Requirements: `bash`, `git`, `curl`, Python 3.9 or newer. On Windows use Git Bash; the scripts probe for a working `python3` or `python` because `python3` is often the Store stub there.

## Local node builds

```bash
scripts/dev-node.sh build
```

The script builds the reader, writer and coordinator into `target-dev-node/`. It uses Cargo's development profile with incremental compilation and sets `CARGO_PROFILE_DEV_DEBUG=0` by default. Set `CARGO_PROFILE_DEV_DEBUG=line-tables-only` for source locations in backtraces.

Before a build or run, the script clears `debug/incremental/` if its size exceeds 3 GiB and the Cargo build locks are available. Cleanup requires `flock` and covers the usual host build layout, where Cargo keeps intermediates in the target directory. Explicit target triples and separate Cargo build directories have their own caches. Cleanup preserves compiled dependencies and executables. Set `OSS_INCREMENTAL_CACHE_MAX_MIB` to change the limit or `0` to disable cleanup. Use `OSS_DEV_TARGET_DIR` to move the managed cache. A different `CARGO_TARGET_DIR` selects a caller-managed cache.

To run the node against a local file store, pass the store path and node ID. The default HTTP address is `127.0.0.1:9200`.

```bash
OSS_STORE=fs OSS_FS_ROOT=/tmp/oss-local-store OSS_NODE_ID=local scripts/dev-node.sh run
```

## Claude cloud sandboxes

The sandbox is Linux without Docker. Set the environment's setup script to:

```bash
scripts/bootstrap.sh --no-gate
```

The network policy must allow `static.rust-lang.org`, `sh.rustup.rs`, `crates.io`, `index.crates.io`, `static.crates.io` and `github.com` (git dependencies). If the network is closed, commit a `cargo vendor` directory and point `.cargo/config.toml` at it.

## CI

GitHub Actions on plain `ubuntu-24.04` runners, no containers: one path-aware job per PR, and a nightly run for coverage, mutants and arm64. See [ci.md](ci.md).
