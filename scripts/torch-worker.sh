#!/usr/bin/env bash
# The gates of tools/torch-worker (docs/adr/0096), which is outside the main workspace so
# `--workspace` never reaches it: fmt, clippy with warnings denied, and its tests, which run
# the real libtorch. libtorch is read from $LIBTORCH, or from the PyTorch install that
# `python3` has (`pip install torch==2.15.0 --index-url https://download.pytorch.org/whl/cpu`).
set -euo pipefail
cd "$(dirname "$0")/../tools/torch-worker"

if [ -z "${LIBTORCH:-}" ]; then
  export LIBTORCH_USE_PYTORCH=1
  lib=$(python3 -c 'import os, torch; print(os.path.join(os.path.dirname(torch.__file__), "lib"))')
else
  lib="$LIBTORCH/lib"
fi
# The binding's own version pairing is for a PyTorch it knows; the TorchScript calls used
# here are stable across it.
export LIBTORCH_BYPASS_VERSION_CHECK=1
export LD_LIBRARY_PATH="$lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# The node over the real worker: the server test that deploys the tiny highlighter and
# asks it a question (it skips without these two variables).
cargo build --locked
export OSS_ML_TORCH_WORKER="$PWD/target/debug/oss-torch-worker" OSS_ML_LIBTORCH_PATH="$lib"
cd ../..
cargo test -p oss-node --all-features --test server ml_torch
