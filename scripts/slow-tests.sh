#!/usr/bin/env bash
# Run only explicitly slow tests, including in shared integration binaries.
#   scripts/slow-tests.sh [--list]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
. scripts/lib/py.sh
py scripts/slow-tests.py "$@"
