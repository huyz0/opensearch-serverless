#!/usr/bin/env python3
"""Plugin registers go through the plugin state store, never the blob store.

docs/specs/ebs-plugin-state (AC-6): the files listed below keep their
registers in the state store `oss_meta::plugin_state` hands them, so a node
chooses where plugin registers live in one place. A call of a blob store's
own register method (`read_register`, `swap_register`, `create_register`,
`delete_register`) in one of them would put a register back in the bucket,
apart from the rest of its protocol. Content blobs stay on the blob store
and are not checked.

The call is matched across line breaks (rustfmt splits a long one as
`self.store` then `.read_register(` on the next line), with line comments
removed.

Cannot catch: a register reached through a helper in another file, a file
that keeps plugin registers and is not listed, or a call on a line after a
`//` inside a string literal.
"""
import re
import sys

from checklib import read, report, tracked

# Each listed file must exist where its crate does: a renamed one is caught.
CONVERTED = (
    "crates/meta/src/ad_checkpoint.rs",
    "crates/meta/src/alerts.rs",
    "crates/meta/src/monitors.rs",
    "crates/meta/src/plugin_jobs.rs",
    "crates/meta/src/registry_rev.rs",
    "crates/meta/src/schedule_registry.rs",
    "crates/node/src/ip2geo/datasource.rs",
    "crates/node/src/ip2geo/reclaim.rs",
    "crates/node/src/ip2geo/store.rs",
)
# Every file under these directories is checked, so a new submodule is too.
CONVERTED_DIRS = ("crates/meta/src/schedule_registry/",)
CALL = re.compile(r"(?:\.|::)\s*(read_register|swap_register|create_register|delete_register)\s*\(")
COMMENT = re.compile(r"//[^\n]*")


def main():
    present = set(tracked({".rs"}))
    hits = []
    listed = list(CONVERTED) + sorted(r for r in present if r.startswith(CONVERTED_DIRS))
    for rel in listed:
        if rel not in present:
            # A tree without the crate (a check's own fixture) has none to list.
            if "crates/meta/src/lib.rs" not in present:
                continue
            hits.append(f"{rel}: listed in check-plugin-registers.py but not in the tree")
            continue
        # Line comments blanked, line breaks kept, so a match maps to its line.
        text = COMMENT.sub("", read(rel))
        for m in CALL.finditer(text):
            n = text.count("\n", 0, m.start()) + 1
            hits.append(f"{rel}:{n}: a plugin register through the blob store's {m.group(1)}; use the plugin state store")
    return report("check-plugin-registers", hits)


if __name__ == "__main__":
    sys.exit(main())
