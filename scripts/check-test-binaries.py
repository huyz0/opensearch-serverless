#!/usr/bin/env python3
"""A merged integration-test binary holds no global allocator.

A crate's tests live in one binary, `tests/it/` ([ADR 0070](../docs/adr/0070-each-crate-builds-its-integration-tests-as-one-binary.md)).
A `#[global_allocator]` is a property of the whole binary, so a file that
installs one would change every other test's allocator and the memory it
measures: such a file stays a test target of its own, outside `tests/it/`.

In a crate whose tests are merged (it has tests/it/main.rs), a new test file
goes inside tests/it/: a test target outside it (`tests/<name>.rs`,
`tests/<dir>/main.rs`) that installs no global allocator must be listed, with
its reason, in scripts/test-binaries.txt, and a line there whose file is gone,
merged, or installs an allocator is stale. A crate not merged yet is not
checked, so its merge is one change of its own.

Cannot catch: a test that reads process-global state (an environment variable,
a static) and breaks beside the others; the suite run under both runners does.
"""
import re
import sys

from checklib import read, report, tracked

ALLOCATOR = re.compile(r"#\[\s*global_allocator\s*\]")
TARGET = re.compile(r"^(crates|plugins|tools)/[^/]+/tests/(?!it/main\.rs$)([^/]+\.rs|[^/]+/main\.rs)$")
LIST = "scripts/test-binaries.txt"
REASONS = {"unmerged", "own-state", "harness"}


def allocates(rel, files):
    """True when the test target at rel installs a global allocator."""
    if rel.endswith("/main.rs"):
        top = rel[: -len("main.rs")]
        return any(ALLOCATOR.search(read(f)) for f in files if f.startswith(top))
    return bool(ALLOCATOR.search(read(rel)))


def listed(hits):
    """The allowed test targets of LIST; malformed lines go to hits."""
    rows = {}
    for n, line in enumerate(read(LIST).splitlines(), start=1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) != 2 or parts[1] not in REASONS:
            hits.append(f"{LIST}:{n}: expected '<path>  <reason>' with a reason in {sorted(REASONS)}")
            continue
        rows[parts[0]] = n
    return rows


def main():
    hits = []
    files = list(tracked({".rs"}))
    for rel in files:
        if "/tests/it/" in rel and ALLOCATOR.search(read(rel)):
            hits.append(f"{rel}: a global allocator in the merged test binary; make it a test target of its own outside tests/it/")
    rows = listed(hits)
    merged = {rel[: -len("it/main.rs")] for rel in files if re.search(r"/tests/it/main\.rs$", rel)}
    targets = {rel for rel in files if TARGET.match(rel) and rel[: rel.index("/tests/") + 7] in merged}
    for rel in sorted(targets):
        if rel not in rows and not allocates(rel, files):
            hits.append(f"{rel}: a test binary of its own; put the file in its crate's tests/it/ as a module (ADR 0070)")
    for rel, n in sorted(rows.items(), key=lambda r: r[1]):
        if rel not in targets:
            hits.append(f"{LIST}:{n}: {rel} is no test target outside tests/it/ any more; drop the line")
        elif allocates(rel, files):
            hits.append(f"{LIST}:{n}: {rel} installs a global allocator, which already keeps it apart; drop the line")
    return report("check-test-binaries", hits)


if __name__ == "__main__":
    sys.exit(main())
