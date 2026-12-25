#!/usr/bin/env python3
"""An index's storage mode, and the node's coordination mode, are read in
one place, and everything else asks for a capability (ADR 0218).

`oss_format::EngineCaps` answers what an index's engine can and must do,
resolved from its record by `crates/format/src/storage_mode.rs`. A caller
that branched on the mode itself (`on_node_disks`, `off_hybrid`, the
`index.serverless.storage.mode` key, a comparison with `EngineCaps::EBS`)
would grow one more branch for each new engine, so outside the files below
these are refused in shipping code: the identifiers `STORAGE_MODE_KEY` and
`STORAGE_MODE`, the whole string literal `"index.serverless.storage.mode"`,
calls of `on_node_disks(` or `off_hybrid(`, the named engines
`EngineCaps::HYBRID` and `EngineCaps::EBS`, the whole literal
`"serverless.node.coordination"`, and `feature = "stock"` in any form
(`cfg`, `cfg(not(...))`, `cfg(all(...))`, `cfg_attr`).

Each pattern has its own allowed files. The storage mode: the definition,
the setting's create-time validation, and the descriptor decoding and
write-log choice that still read the parsed settings. The coordination
mode and the stock feature: the node profile (`crates/node/src/profile/`),
the one place that chooses the coordination. Each allowed file that exists
must still hold a match of a pattern it is allowed, or the check asks for
its entry to be removed, so the lists only shrink.

Test files and `#[cfg(test)]` items are not scanned, and a line is cut at
its first `//`. Cannot catch: a branch on a capability that stands in for
the mode, a mode read through a helper with another name or built by a
macro, a pattern inside a block comment (seen, so refused), a `match` on
the node profile, or which callers read `EngineCaps` (ADR 0218 asks for
both; they are review's until the profile and engine registry exist).
"""
import re
import sys

from checklib import is_test_file, read, report, shipping, tracked

# Where a mode may be read: the engine resolution, its re-export, the
# setting's definition and create-time validation (the create route and
# its ebs-only form), and the descriptor
# decoding and write-log choice over parsed settings.
STORAGE_ALLOWED = frozenset({
    "crates/format/src/lib.rs",
    "crates/format/src/storage_mode.rs",
    "crates/node/src/copies_setting.rs",
    "crates/node/src/create_settings.rs",
    "crates/node/src/descriptor_routes.rs",
    "crates/node/src/index_route.rs",
    "crates/node/src/index_route/ebs_only.rs",
    "crates/node/src/write_log.rs",
    # The stock catalog's marker: the one place a stock cluster's marker maps to the mode (ADR 0218).
    "crates/node/src/stock/catalog/marker.rs",
})
# Where the node's coordination is chosen.
PROFILE_ALLOWED = frozenset({
    "crates/node/src/profile/mod.rs",
})
STORAGE_FIX = "ask oss_format::EngineCaps for the capability instead (ADR 0218)"
PROFILE_FIX = "only the node profile in crates/node/src/profile/ chooses the coordination (ADR 0218)"
# (pattern, why, the files allowed to match it, what to do instead)
PATTERNS = [
    (re.compile(r"\bSTORAGE_MODE(?:_KEY)?\b"), "names the storage mode setting", STORAGE_ALLOWED, STORAGE_FIX),
    (re.compile(r'"index\.serverless\.storage\.mode"'), "names the storage mode key", STORAGE_ALLOWED, STORAGE_FIX),
    (re.compile(r"\b(?:on_node_disks|off_hybrid)\s*\("), "branches on the storage mode", STORAGE_ALLOWED, STORAGE_FIX),
    (re.compile(r"\bEngineCaps::(?:HYBRID|EBS)\b"), "compares with a named engine", STORAGE_ALLOWED, STORAGE_FIX),
    (re.compile(r'"serverless\.node\.coordination"'), "reads the coordination mode", PROFILE_ALLOWED, PROFILE_FIX),
    (re.compile(r'\bfeature\s*=\s*"stock"'), "builds code for or without stock mode", PROFILE_ALLOWED, PROFILE_FIX),
]
ALLOWED = STORAGE_ALLOWED | PROFILE_ALLOWED


def main():
    hits = []
    seen = set()
    files = set(tracked({".rs"}))
    for rel in sorted(files):
        if not rel.startswith("crates/") or "/src/" not in rel or is_test_file(rel):
            continue
        for n, line in shipping(read(rel).splitlines()):
            code = line.split("//", 1)[0]
            for pattern, why, allowed, fix in PATTERNS:
                if pattern.search(code):
                    if rel in allowed:
                        seen.add(rel)
                    else:
                        hits.append(f"{rel}:{n}: {why}; {fix}")
    for rel in sorted((ALLOWED & files) - seen):
        hits.append(f"{rel}: allowed to read a mode but no longer does; "
                    "remove it from STORAGE_ALLOWED or PROFILE_ALLOWED in scripts/check-mode-branches.py")
    return report("check-mode-branches", hits)


if __name__ == "__main__":
    sys.exit(main())
