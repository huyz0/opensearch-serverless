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
(`cfg`, `cfg(not(...))`, `cfg(all(...))`, `cfg_attr`). The last two are
refused everywhere until the node profile that reads them exists.

The files allowed are the definition, the setting's create-time
validation, and the descriptor decoding and write-log choice that still
read the parsed settings; each that exists must still hold a match, or the check asks
for its entry to be removed, so the list only shrinks.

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

# (pattern, why, whether the files in ALLOWED may match it)
PATTERNS = [
    (re.compile(r"\bSTORAGE_MODE(?:_KEY)?\b"), "names the storage mode setting", True),
    (re.compile(r'"index\.serverless\.storage\.mode"'), "names the storage mode key", True),
    (re.compile(r"\b(?:on_node_disks|off_hybrid)\s*\("), "branches on the storage mode", True),
    (re.compile(r"\bEngineCaps::(?:HYBRID|EBS)\b"), "compares with a named engine", True),
    # No file may read these yet: the node profile that will is not built.
    (re.compile(r'"serverless\.node\.coordination"'), "reads the coordination mode", False),
    (re.compile(r'\bfeature\s*=\s*"stock"'), "builds code for or without stock mode", False),
]
# Where a mode may be read: the engine resolution, its re-export, the
# setting's definition and create-time validation (the create route and
# its ebs-only form), and the descriptor
# decoding and write-log choice over parsed settings.
ALLOWED = {
    "crates/format/src/lib.rs",
    "crates/format/src/storage_mode.rs",
    "crates/node/src/copies_setting.rs",
    "crates/node/src/create_settings.rs",
    "crates/node/src/descriptor_routes.rs",
    "crates/node/src/index_route.rs",
    "crates/node/src/index_route/ebs_only.rs",
    "crates/node/src/write_log.rs",
}
def main():
    hits = []
    seen = set()
    files = set(tracked({".rs"}))
    for rel in sorted(files):
        if not rel.startswith("crates/") or "/src/" not in rel or is_test_file(rel):
            continue
        for n, line in shipping(read(rel).splitlines()):
            code = line.split("//", 1)[0]
            for pattern, why, may in PATTERNS:
                if pattern.search(code):
                    if may and rel in ALLOWED:
                        seen.add(rel)
                    else:
                        hits.append(f"{rel}:{n}: {why}; ask oss_format::EngineCaps for the "
                                    "capability instead (ADR 0218)")
    for rel in sorted((ALLOWED & files) - seen):
        hits.append(f"{rel}: allowed to read the storage mode but no longer does; "
                    "remove it from ALLOWED in scripts/check-mode-branches.py")
    return report("check-mode-branches", hits)


if __name__ == "__main__":
    sys.exit(main())
