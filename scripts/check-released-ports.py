#!/usr/bin/env python3
"""No test takes a port by binding port 0 and letting the listener go.

Such a port lies in the kernel's ephemeral range: another test's `bind(0)`
or an outgoing connection can take it before the node, emulator or "nothing
listens here" check uses it, and the test fails or passes by chance. Use
`oss_testkit::ports::spare_port()`, which reserves a port below that range
for the test process's lifetime, or keep the listener and hand it over.

Flags, in any Rust file, a `bind(...:0)` whose listener is not kept:
  - `.local_addr()` chained onto the bind in the same statement (the
    temporary listener is dropped at its end), or
  - `let x = ...bind(...:0)...;` followed by `drop(x)` within five lines.

Cannot catch: a listener moved into a helper that drops it, or one dropped
further away.
"""
import re
import sys

from checklib import read, report, tracked

BIND_ZERO = r"""bind\(\s*(?:"127\.0\.0\.1:0"|"0\.0\.0\.0:0"|"localhost:0"|\(\s*"127\.0\.0\.1"\s*,\s*0\s*\))\s*\)"""
CHAINED = re.compile(BIND_ZERO + r"[^;{}]*?\.local_addr\(\)")
LET = re.compile(r"let\s+(\w+)\s*=[^;]*?" + BIND_ZERO)
WINDOW = 5
WHY = "a port taken with bind(0) and let go can be reused by another test first: use oss_testkit::ports::spare_port() or keep the listener"


def problems(text):
    """(line number, message) for each released port in `text`."""
    out = []
    for m in CHAINED.finditer(text):
        out.append((text.count("\n", 0, m.start()) + 1, WHY))
    lines = text.splitlines()
    for m in LET.finditer(text):
        n = text.count("\n", 0, m.start())
        dropped = re.compile(rf"\bdrop\(\s*{re.escape(m.group(1))}\s*\)")
        if any(dropped.search(line) for line in lines[n:n + WINDOW + 1]):
            out.append((n + 1, WHY))
    return out


def main():
    hits = []
    for rel in tracked({".rs"}):
        for n, msg in problems(read(rel)):
            hits.append(f"{rel}:{n}: {msg}")
    return report("check-released-ports", hits)


if __name__ == "__main__":
    sys.exit(main())
