#!/usr/bin/env bash
# Cargo target runner (CARGO_TARGET_<TRIPLE>_RUNNER): runs a test binary with a
# cap on its writable private memory (RLIMIT_DATA: heap, anonymous maps, thread
# stacks; not the reserved-but-unused address space that `ulimit -v` counts,
# which made tests that start many threads fail to spawn them), so a test, or a mutant, that allocates without
# stopping fails with an allocation error in its own process instead of taking
# the runner down. A mutated loop bound in a decoder pushes into a Vec until
# the runner's 16 GB are gone and GitHub reports "The runner has received a
# shutdown signal". The test is then failed, which is what a
# mutant must do to count as caught.
#
# MEMCAP_KIB sets the cap in KiB (default 3 GiB per test process; nextest runs
# one process per test, four at a time on the runner). Linux only.
#
# `commit_cost` starts a whole cluster in one process (about 1,050 threads,
# each with a 2 MiB stack that counts against the cap): it peaks near 2.8 GiB
# of the 3 GiB, so a slower runner failed to spawn a thread and the process
# aborted (SIGABRT, "failed to spawn thread: Resource temporarily unavailable").
# It runs alone (`threads-required` in .config/nextest.toml), so its cap is 6 GiB.
set -eu
cap=3145728
case "$(basename "${1:-}")" in
    commit_cost-*) cap=6291456 ;;
esac
ulimit -d "${MEMCAP_KIB:-$cap}"
exec "$@"
