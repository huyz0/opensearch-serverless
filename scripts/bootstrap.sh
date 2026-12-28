#!/usr/bin/env bash
# One command from a fresh clone to a green gate, on Linux (including Claude
# cloud sandboxes), macOS, and Windows under Git Bash. No Docker anywhere:
# tests use an in-process S3 emulator, never a container.
#
#   scripts/bootstrap.sh          install what is missing, then run the gate
#   scripts/bootstrap.sh --no-gate   install only
#   --no-sccache                     leave sccache out (with either form)
#
# What it installs, each only when absent: rustup and the toolchain pinned in
# rust-toolchain.toml (with rustfmt, clippy, llvm-tools), cargo-llvm-cov,
# sccache as the user's rustc wrapper, and the repo's git hooks.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
. scripts/lib/py.sh

say() { echo "bootstrap: $*"; }

gate=1 sccache=1
for arg in "$@"; do
  case "$arg" in
    --no-gate) gate=0 ;;
    --no-sccache) sccache=0 ;;
    *) say "unknown argument: $arg"; exit 2 ;;
  esac
done

if ! command -v cargo >/dev/null 2>&1; then
  if ! command -v rustup >/dev/null 2>&1; then
    say "installing rustup (minimal profile)"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
  fi
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

# `rustup show` installs the toolchain rust-toolchain.toml pins, with its
# components, when it is missing.
say "toolchain: $(rustup show active-toolchain 2>/dev/null || true)"
rustup show >/dev/null

if ! cargo llvm-cov --version >/dev/null 2>&1; then
  say "installing cargo-llvm-cov"
  cargo install cargo-llvm-cov --locked
fi

py -c 'pass' || { say "python 3.9+ is required for the check scripts"; exit 1; }

# sccache keeps library compiles in a local cache by the hash of their
# inputs, so a return to an earlier branch, or crates.io and git dependencies
# in another target directory or worktree, reuse what was compiled before.
# It is set in the user's Cargo config, not the repo's, so a machine without
# it still builds. Local disk cache only: no remote backends compiled in.
if [ "$sccache" = 1 ]; then
  if ! command -v sccache >/dev/null 2>&1; then
    say "installing sccache"
    cargo install sccache --locked --no-default-features
  fi
  if [ -n "${RUSTC_WRAPPER:-}${CARGO_BUILD_RUSTC_WRAPPER:-}" ]; then
    say "a rustc wrapper is already set in the environment; leaving it"
  else
    say "$(py scripts/lib/cargo-wrapper.py "${CARGO_HOME:-$HOME/.cargo}")"
  fi
fi

if git rev-parse --git-dir >/dev/null 2>&1; then
  scripts/setup-hooks.sh
fi

if [ "$gate" = 1 ]; then
  say "running the gate"
  scripts/gate.sh
fi
say "done"
