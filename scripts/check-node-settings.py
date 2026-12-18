#!/usr/bin/env python3
"""The node-settings name table matches the code (ADR 0217).

`crates/node/src/boot/persisted/node_settings/names.tsv` has one row per node-local
boot value: the `OSS_*` name the code reads and the key that sets it in `opensearch.yml`
or `-E`. Fails on: a malformed row, a name or key listed twice, a key outside
`serverless.node.`, `serverless.membership.k8s.`, `node.name`, `cluster.name` and
`discovery.seed_hosts`, a name
no source under crates/ reads as a string literal (a stale row), and a name the moved-knob
table answers from the cluster register (a row would let a file set what is ignored).

Cannot catch: a boot value read by name that has no row (it stays environment-only, with
the legacy warning), or a name built at run time.
"""
import re
import sys

from checklib import read, report, tracked

TABLE = "crates/node/src/boot/persisted/node_settings/names.tsv"
MOVED = "crates/node/src/boot/persisted/"
KEY_OK = re.compile(r"^(serverless\.node\.[a-z0-9_]+|serverless\.membership\.k8s\.[a-z0-9_]+|node\.name|cluster\.name|discovery\.seed_hosts)$")


def main():
    hits = []
    rows = []
    for n, line in enumerate(read(TABLE).splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) != 2 or not re.fullmatch(r"OSS_[A-Z0-9_]+", parts[0]):
            hits.append(f"{TABLE}:{n}: not `OSS_NAME<TAB>key`: {line!r}")
            continue
        name, key = parts
        if not KEY_OK.match(key):
            hits.append(f"{TABLE}:{n}: key [{key}] is not a node-local setting name")
        rows.append((name, key))
    for column, label in ((0, "name"), (1, "key")):
        seen = set()
        for row in rows:
            if row[column] in seen:
                hits.append(f"{TABLE}: {label} [{row[column]}] is listed twice")
            seen.add(row[column])
    sources = {}
    for rel in tracked({".rs"}):
        if rel.startswith("crates/") and "/node_settings/" not in rel:
            sources[rel] = read(rel)
    moved = "".join(t for rel, t in sources.items() if rel.startswith(MOVED))
    everything = "".join(sources.values())
    for name, key in rows:
        literal = f'"{name}"'
        if literal not in everything:
            hits.append(f"{TABLE}: [{name}] is read nowhere under crates/ (a stale row)")
        if literal in moved:
            hits.append(f"{TABLE}: [{name}] is a moved knob (a cluster setting); it has no node setting")
    return report("check-node-settings", hits)


if __name__ == "__main__":
    sys.exit(main())
