#!/usr/bin/env python3
"""Every seam declared in code has a row in docs/providers.md, and the reverse.

A seam is `Seam::new("<id>", "<key>", Scope::<scope>, ...)` in a Rust source
under crates/. Fails on: a declaration with no row in the table, a row with no
declaration, a row whose key or scope differs from the declaration, a
`ClusterAtStart` seam whose key is not a `serverless.` setting, and a
`Bootstrap` seam whose key is not an environment name (ADR 0197, ADR 0191).
The seam type's own tests declare a sample and are not scanned.

Cannot catch: a seam built without `Seam::new`, or a row that lists the wrong
providers.
"""
import re
import sys

from checklib import read, report, tracked

DECL = re.compile(r'Seam::new\(\s*"([a-z_]+)"\s*,\s*"([^"]+)"\s*,\s*Scope::(Bootstrap|ClusterAtStart)\b')
ROW = re.compile(r"^\|\s*`([a-z_]+)`\s*\|\s*`([^`]+)`\s*\|\s*(bootstrap|cluster-at-start)\s*\|")
LABEL = {"Bootstrap": "bootstrap", "ClusterAtStart": "cluster-at-start"}
EXEMPT = {"crates/types/src/provider.rs"}  # holds a sample seam for its tests
DOC = "docs/providers.md"


def main():
    declared = {}
    hits = []
    for rel in tracked({".rs"}):
        if not rel.startswith("crates/") or rel in EXEMPT:
            continue
        for seam, key, scope in DECL.findall(read(rel)):
            declared[seam] = (key, LABEL[scope], rel)
            if scope == "ClusterAtStart" and not key.startswith("serverless."):
                hits.append(f"{rel}: seam {seam} is cluster-at-start but its key [{key}] is not a serverless.* setting")
            if scope == "Bootstrap" and not re.fullmatch(r"[A-Z][A-Z0-9_]*", key):
                hits.append(f"{rel}: seam {seam} is bootstrap but its key [{key}] is not an environment name")
    try:
        doc = read(DOC)
    except FileNotFoundError:
        doc = ""
    rows = {}
    for line in doc.splitlines():
        m = ROW.match(line)
        if m:
            rows[m.group(1)] = (m.group(2), m.group(3))
    for seam, (key, scope, rel) in sorted(declared.items()):
        if seam not in rows:
            hits.append(f"{rel}: seam {seam} has no row in {DOC}")
        elif rows[seam] != (key, scope):
            hits.append(f"{DOC}: seam {seam} says {rows[seam]} but {rel} declares {(key, scope)}")
    for seam in sorted(set(rows) - set(declared)):
        hits.append(f"{DOC}: row for seam {seam} has no declaration")
    return report("check-providers", hits)


if __name__ == "__main__":
    sys.exit(main())
