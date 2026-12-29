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

A file under tests/it/ whose doc header says it needs its own binary or
process (it sets process-wide state) is refused: it stays a target of its own,
listed `own-state`. A proptest seed file must still be read: proptest looks for
`tests/<name>.proptest-regressions` beside a test target `tests/<name>.rs`, and
for `tests/proptest-regressions/<path>.txt` under a binary whose main.rs sits
in `tests/<dir>/` beside `<path>.rs`; a seed file a moved test no longer reads
is refused.

A command written in the tree (`--test <name>` in a doc, a comment or a
script) must name a test target that exists, so a merged file's run recipe
names `--test it`. VERIFIED.md files record past runs and are left as they
were.

Cannot catch: a test that reads process-global state (an environment variable,
a static) and breaks beside the others; the suite run under both runners does.
"""
import re
import sys

from checklib import read, report, tracked

ALLOCATOR = re.compile(r"#\[\s*global_allocator\s*\]")
TARGET = re.compile(r"^(crates|plugins|tools)/[^/]+/tests/(?!it/main\.rs$)([^/]+\.rs|[^/]+/main\.rs)$")
LIST = "scripts/test-binaries.txt"
OWN = re.compile(r"(?i)\bits own (test )?binary\b|(^|[.:]\s*)own process:|owns the process-wide")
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
    for rel in files:
        if "/tests/it/" in rel and not rel.endswith("/main.rs"):
            header = " ".join(l[3:].strip() for l in read(rel).splitlines()[:8] if l.startswith("//!"))
            if OWN.search(header):
                hits.append(f"{rel}: its header says it needs a process of its own; keep it a test target outside tests/it/, listed own-state")
    for rel in tracked():
        seed = re.match(r"^(.*/tests)/(?:([^/]+)\.proptest-regressions|proptest-regressions/(.+)\.txt)$", rel)
        if not seed:
            continue
        tests, beside, parallel = seed.groups()
        if beside and f"{tests}/{beside}.rs" in files:
            continue
        if parallel and any(f.startswith(tests + "/") and f.endswith(f"/{parallel}.rs")
                            and f[: -len(parallel) - 3] + "main.rs" in files
                            and f[len(tests) + 1:].count("/") == parallel.count("/") + 1
                            for f in files):
            continue
        hits.append(f"{rel}: no test proptest would read these seeds for; move it beside the test's new path")
    names = {"it"}
    for rel in files:
        tm = re.match(r"^(?:crates|plugins|tools)/[^/]+/tests/([^/]+?)(?:\.rs|/main\.rs)$", rel)
        if tm:
            names.add(tm.group(1))
    for rel in tracked({".toml"}):
        names.update(re.findall(r'^\s*name\s*=\s*"([^"]+)"', read(rel), re.M))
    for rel in tracked({".md", ".rs", ".sh", ".py", ".java", ".yml", ".toml"}):
        # Dated records of past runs, and the planted cases of the self-test.
        if rel.endswith("VERIFIED.md") or rel == "scripts/selftest-checks.py":
            continue
        for n, line in enumerate(read(rel).splitlines(), start=1):
            for name in re.findall(r"--test ([a-z0-9_]+)\b", line):
                if name not in names and f'"--test {name}' not in line:
                    hits.append(f"{rel}:{n}: --test {name} names no test target; a merged file runs as --test it {name}::")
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
