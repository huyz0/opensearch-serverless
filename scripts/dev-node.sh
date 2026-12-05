#!/usr/bin/env bash
# Build or run the local node with a separate development cache.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

mode=${1:-run}
if [[ "$#" -gt 1 || ( "$mode" != run && "$mode" != build ) ]]; then
  echo 'usage: scripts/dev-node.sh [run|build]' >&2
  exit 2
fi

dev_target=${OSS_DEV_TARGET_DIR:-$PWD/target-dev-node}
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$dev_target}"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"

limit_mib=${OSS_INCREMENTAL_CACHE_MAX_MIB:-3072}
if [[ ! "$limit_mib" =~ ^[0-9]{1,9}$ ]]; then
  echo 'dev-node: OSS_INCREMENTAL_CACHE_MAX_MIB must be a nonnegative integer in MiB' >&2
  exit 2
fi

profile_dir=$dev_target/debug
incremental_dir=$profile_dir/incremental
if [[ "$CARGO_TARGET_DIR" == "$dev_target" && -d "$incremental_dir" &&
      -f "$profile_dir/.cargo-build-lock" && -f "$profile_dir/.cargo-lock" ]] &&
   [ "$limit_mib" -gt 0 ] && command -v flock >/dev/null; then
  (
    # Cargo takes both locks before building. Skip cleanup while either is held.
    flock -n 9 && flock -n 8 || exit 0
    usage=$(du -sm -- "$incremental_dir") || exit 1
    size_mib=${usage%%[[:space:]]*}
    if [ "$size_mib" -gt "$limit_mib" ]; then
      echo "dev-node: clearing ${size_mib} MiB of incremental state (limit ${limit_mib} MiB)" >&2
      rm -rf -- "$incremental_dir"
    fi
  ) 9<"$profile_dir/.cargo-build-lock" 8<"$profile_dir/.cargo-lock" ||
    echo 'dev-node: incremental cache cleanup could not run' >&2
fi

exec cargo "$mode" --locked -p oss-node --bin oss-node --features writer,coordinator
