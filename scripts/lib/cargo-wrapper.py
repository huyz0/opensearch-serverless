"""Sets sccache as the rustc wrapper in a Cargo home's config, once.

Usage: cargo-wrapper.py CARGO_HOME. Prints what it did. Leaves the file
alone when it already names a wrapper in any form (`[build]` table,
`build.rustc-wrapper` dotted key, inline `build = {...}`). Cargo reads the
legacy `config` over `config.toml` when both exist, so that one is edited
when present.
"""

import os
import re
import sys

LINE = 'rustc-wrapper = "sccache"'
BUILD_TABLE = re.compile(r"^\s*\[build\]\s*(#.*)?$")
ANY_TABLE = re.compile(r"^\s*\[")
WRAPPER = re.compile(r"^\s*(build\s*\.\s*)?rustc-wrapper\s*=")
BUILD_KEY = re.compile(r"^\s*build\s*(=|\.)")


def target(home):
    legacy = os.path.join(home, "config")
    return legacy if os.path.isfile(legacy) else os.path.join(home, "config.toml")


def edit(text):
    """The new text, or None when a wrapper or a non-table `build` is set."""
    lines = text.splitlines()
    in_build, top, build_at = False, True, None
    for n, line in enumerate(lines):
        if BUILD_TABLE.match(line):
            in_build, top, build_at = True, False, n
            continue
        if ANY_TABLE.match(line):
            in_build, top = False, False
            continue
        if in_build and WRAPPER.match(line):
            return None
        if top and (WRAPPER.match(line) or BUILD_KEY.match(line)):
            return None
    if build_at is None:
        lines += ["", "[build]", LINE]
    else:
        lines.insert(build_at + 1, LINE)
    return "\n".join(lines) + "\n"


def main():
    path = target(sys.argv[1])
    text = open(path, encoding="utf-8").read() if os.path.isfile(path) else ""
    new = edit(text)
    if new is None:
        print(f"a rustc wrapper or build setting is already in {path}; leaving it")
        return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(new)
    print(f"sccache set as the rustc wrapper in {path} (delete the line {LINE!r} to undo)")


if __name__ == "__main__":
    main()
