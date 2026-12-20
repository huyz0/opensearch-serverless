#!/usr/bin/env python3
"""A shard's commit register is swapped in one place only.

docs/specs/ebs-copy-confirm (part 2c): every swap of a shard's commit asks
the copy gate first, so `ShardPublisher::swap_commit` in
crates/writer/src/publish/gate.rs is the one source file under
crates/*/src that may call `register.swap(`. Any other call would publish a
commit no holder confirmed.

The call is matched across line breaks (rustfmt splits a long one as
`self.register` then `.swap(` on the next line), with line comments removed.

Cannot catch: a swap through a register held under another name (`let r =
&self.register; r.swap(`), `CommitRegister::swap(&*register, ..)`, a manifest
written with the store's own `swap_register`, or a second swap inside
gate.rs itself.
"""
import re
import sys

from checklib import read, report, tracked

HOME = "crates/writer/src/publish/gate.rs"
SWAP = re.compile(r"\bregister\s*\.\s*swap\s*\(")
COMMENT = re.compile(r"//[^\n]*")
SRC = re.compile(r"^crates/[^/]+/src/.*\.rs$")


def main():
    hits = []
    for rel in sorted(tracked({".rs"})):
        if not SRC.match(rel) or rel == HOME:
            continue
        # Line comments blanked, line breaks kept, so a match maps to its line.
        text = COMMENT.sub("", read(rel))
        for m in SWAP.finditer(text):
            n = text.count("\n", 0, m.start()) + 1
            hits.append(f"{rel}:{n}: a commit register swapped outside {HOME}'s swap_commit")
    return report("check-register-swaps", hits)


if __name__ == "__main__":
    sys.exit(main())
