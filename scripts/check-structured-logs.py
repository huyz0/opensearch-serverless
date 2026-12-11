#!/usr/bin/env python3
"""Shipped code logs through `oss_obs`, never `println!` or `eprintln!`.

A line written by `oss_obs::info!` and its siblings is one JSON object with
the request's trace id, opaque id and tenant, the node, and named fields, so a
log can be filtered by them instead of searched as text (ADR 0206). A raw print
carries none of that.

Scanned: Rust sources under `crates/*/src/` and `plugins/*/src/`, up to the
first `#[cfg(test)]` line of a file. Not scanned: `main.rs` and `build.rs`
(an entry point prints its own startup lines), test files, benches, and the
crates in EXEMPT (a test helper, a standalone tool).

Cannot catch: a print through `write!` to standard error, or a log hidden in a
macro defined elsewhere.
"""
import re
import sys

from checklib import read, report, tracked

PRINT = re.compile(r"\b(?:e?println|e?print|dbg)!\s*\(")
EXEMPT = ("crates/testkit/", "crates/chunkjson/", "crates/xmldsig/", "crates/edge/build.rs")
SRC = re.compile(r"^(?:crates|plugins)/[^/]+/src/")


def skipped(rel):
    name = rel.rsplit("/", 1)[-1]
    return (
        not SRC.match(rel)
        or rel.startswith(EXEMPT)
        or name in ("main.rs", "build.rs", "tests.rs")
        or name.endswith("_tests.rs")
        or "/tests/" in rel
        or "/bin/" in rel
    )


def main():
    hits = []
    for rel in tracked({".rs"}):
        if skipped(rel):
            continue
        for n, line in enumerate(read(rel).splitlines(), 1):
            if line.strip().startswith("#[cfg(test)]"):
                break
            code = line.split("//", 1)[0]
            if PRINT.search(code):
                hits.append(f"{rel}:{n}: log with oss_obs::{{error,warn,info,debug}}! and named fields, not a raw print (ADR 0206)")
    return report("check-structured-logs", hits)


if __name__ == "__main__":
    sys.exit(main())
