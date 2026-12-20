#!/usr/bin/env python3
"""A node builds every store over the deployment's registers in one place.

The catalog, its change stripes, the cluster configuration, the node leases,
points in time,
snapshot captures and restores, shard heads, bucket manifests, commit
registers and the reader's pooled store each have a constructor that keeps
their registers in the object store. A node whose registers live elsewhere
(docs/specs/metadata-on-state) must build every one of them over that
store, or one reader or writer would see a different catalog from the rest.
So in `crates/node/src` those constructors are named only in
`meta_registers.rs`, which builds each over the node's `MetaRegisters`.
A renamed import of one of those types is refused too, and
`MetaRegisters::default()` is named only where boot picks the home. Test
files and `#[cfg(test)]` items are not scanned. The plugins' registers are
not metadata: their bucket backend is wrapped in `cost_stats.rs`, the one
file that may name `BlobState::new` (`serverless.state.backend` picks it).

Cannot catch: a store built in another crate on a node's behalf, or through
a helper that hides the constructor.
"""
import re
import sys

from checklib import read, report, tracked

CONSTRUCTOR = re.compile(
    r"\b(DescriptorStore|ChangeStripes|ClusterConfig|PointInTimeStore|SnapshotTaker"
    r"|SnapshotRestorer|ShardHeadStore|HeadRegisters|HeadWriters|BucketStore"
    r"|CommitReferences|BlobState|PooledStore|ShardPublisher|Membership)::new\b"
)
RENAMED = re.compile(
    r"\b(DescriptorStore|ChangeStripes|ClusterConfig|PointInTimeStore|SnapshotTaker"
    r"|SnapshotRestorer|ShardHeadStore|HeadRegisters|HeadWriters|BucketStore"
    r"|CommitReferences|BlobState|PooledStore|ShardPublisher|Membership) as \w"
)
DEFAULT = re.compile(r"\bMetaRegisters::default\(\)")
# Where a node may name the object store's own registers: boot (until a
# setting names another home), the read of the cluster configuration
# before boot, the branch command line (run outside a node, it reads its
# source's leases in the bucket), and the assembly's defaults for tests.
DEFAULT_SITES = {
    "crates/node/src/boot/homes.rs",
    "crates/node/src/boot/checkpoint/offline.rs",
    "crates/node/src/boot/mod.rs",
    "crates/node/src/boot/persisted.rs",
    "crates/node/src/assemble_config.rs",
}
# The plugins' own registers, metered, over the bucket.
PLUGIN_STATE = "crates/node/src/cost_stats.rs"
ROOT = "crates/node/src/"
HOME = "crates/node/src/meta_registers.rs"


def is_test(rel):
    return rel.endswith(("_tests.rs", "/tests.rs")) or "/tests/" in rel


def shipping(lines):
    """(line number, line) of each line outside `#[cfg(test)]` items: an
    item ends where the braces it opened close, or at its `;`."""
    pending = False
    depth = 0
    for n, line in enumerate(lines, 1):
        stripped = line.strip()
        if depth < 0:
            # Waiting for the brace of an item whose head spans lines.
            if "{" in line:
                depth = line.count("{") - line.count("}")
            elif stripped.endswith(";"):
                depth = 0
            continue
        if depth:
            depth += line.count("{") - line.count("}")
            continue
        if stripped == "#[cfg(test)]":
            pending = True
            continue
        if pending:
            if stripped.startswith("#["):
                continue
            pending = False
            depth = max(line.count("{") - line.count("}"), 0)
            if depth == 0 and not stripped.endswith(";") and "{" not in line:
                # The item's brace opens on a later line.
                depth = -1
            continue
        yield n, line


def main():
    hits = []
    for rel in tracked({".rs"}):
        if not rel.startswith(ROOT) or is_test(rel) or rel == HOME:
            continue
        for n, line in shipping(read(rel).splitlines()):
            found = CONSTRUCTOR.search(line)
            if found and rel == PLUGIN_STATE and found.group(1) == "BlobState":
                found = None
            if found or RENAMED.search(line):
                hits.append(f"{rel}:{n}: builds a register store's defaulting constructor; "
                            "build it through crate::meta_registers::MetaRegisters")
            if DEFAULT.search(line) and rel not in DEFAULT_SITES:
                hits.append(f"{rel}:{n}: names the object store's registers outside boot; "
                            "take the node's MetaRegisters instead")
    return report("check-register-wiring", hits)


if __name__ == "__main__":
    sys.exit(main())
