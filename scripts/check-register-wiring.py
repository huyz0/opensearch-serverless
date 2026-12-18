#!/usr/bin/env python3
"""A node builds every store over the deployment's registers in one place.

The catalog, its change stripes, the cluster configuration, points in time,
snapshot captures and restores, shard heads, bucket manifests, commit
registers and the reader's pooled store each have a constructor that keeps
their registers in the object store. A node whose registers live elsewhere
(docs/specs/metadata-on-state) must build every one of them over that
store, or one reader or writer would see a different catalog from the rest.
So in `crates/node/src` those constructors are named only in
`meta_registers.rs`, which builds each over the node's `MetaRegisters`.
Test files and `#[cfg(test)]` items are not scanned.

Cannot catch: a store built in another crate on a node's behalf, or through
a helper that hides the constructor.
"""
import re
import sys

from checklib import read, report, tracked

CONSTRUCTOR = re.compile(
    r"\b(DescriptorStore|ChangeStripes|ClusterConfig|PointInTimeStore|SnapshotTaker"
    r"|SnapshotRestorer|ShardHeadStore|HeadRegisters|HeadWriters|BucketStore"
    r"|CommitReferences|BlobState|PooledStore|ShardPublisher)::new\b"
)
ROOT = "crates/node/src/"
HOME = "crates/node/src/meta_registers.rs"


def is_test(rel):
    return rel.endswith(("_tests.rs", "/tests.rs")) or "/tests/" in rel


def shipping(lines):
    """(line number, line) of each line outside `#[cfg(test)]` items."""
    skipping = pending = False
    for n, line in enumerate(lines, 1):
        stripped = line.strip()
        if skipping:
            if line.startswith("}"):
                skipping = False
            continue
        if stripped == "#[cfg(test)]":
            pending = True
            continue
        if pending:
            if stripped.startswith("#["):
                continue
            pending = False
            if stripped.endswith("{"):
                skipping = True
            continue
        yield n, line


def main():
    hits = []
    for rel in tracked({".rs"}):
        if not rel.startswith(ROOT) or is_test(rel) or rel == HOME:
            continue
        for n, line in shipping(read(rel).splitlines()):
            if CONSTRUCTOR.search(line):
                hits.append(f"{rel}:{n}: builds a register store's defaulting constructor; "
                            "build it through crate::meta_registers::MetaRegisters")
    return report("check-register-wiring", hits)


if __name__ == "__main__":
    sys.exit(main())
