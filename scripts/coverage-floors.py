#!/usr/bin/env python3
"""Checks a coverage run against the workspace floor and each crate's floor.

  coverage-floors.py SUMMARY [--floors FILE] [--raise]

SUMMARY is `cargo llvm-cov report --json --summary-only` output. Line
coverage is summed per crate (`crates/<dir>/` and `plugins/<dir>/`); fails
when the workspace is under 95.00% or a crate is more than 0.5 points under
its floor in FILE (default scripts/coverage-floors.tsv), naming each. A crate
with no floor row passes. `--raise` rewrites FILE with each floor raised to
the crate's measured value, rounded down to a tenth: floors never fall.
"""
import json
import math
import pathlib
import re
import sys

WORKSPACE_FLOOR = 95.0
SLACK = 0.5
PATH = re.compile(r"(?:^|/)((?:crates|plugins)/[^/]+)/")
DEFAULT = pathlib.Path(__file__).resolve().parent / "coverage-floors.tsv"


def crates(summary):
    """{crate path: (lines, covered)} and the workspace (lines, covered)."""
    per = {}
    total = [0, 0]
    for f in summary["data"][0]["files"]:
        lines = f["summary"]["lines"]
        n, c = lines["count"], lines["covered"]
        total[0] += n
        total[1] += c
        m = PATH.search(f["filename"].replace("\\", "/"))
        if m:
            got = per.setdefault(m.group(1), [0, 0])
            got[0] += n
            got[1] += c
    return per, total


def pct(n, c):
    return 100.0 * c / n if n else 100.0


def read_floors(path):
    floors = {}
    for line in path.read_text().splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        name, value = line.split("\t")
        floors[name] = float(value)
    return floors


def main(argv):
    args = [a for a in argv if not a.startswith("--")]
    floors_path = DEFAULT
    if "--floors" in argv:
        floors_path = pathlib.Path(argv[argv.index("--floors") + 1])
        args.remove(str(floors_path))
    summary = json.loads(pathlib.Path(args[0]).read_text())
    per, total = crates(summary)
    floors = read_floors(floors_path) if floors_path.exists() else {}
    problems = []
    workspace = pct(*total)
    print(f"workspace lines: {workspace:.2f}% ({total[1]} of {total[0]})")
    if workspace < WORKSPACE_FLOOR:
        problems.append(f"workspace {workspace:.2f}% is under {WORKSPACE_FLOOR:.2f}%"
                        f" ({math.ceil(total[0] * WORKSPACE_FLOOR / 100) - total[1]} lines short)")
    for name in sorted(per):
        now = pct(*per[name])
        floor = floors.get(name)
        if floor is not None and now < floor - SLACK:
            problems.append(f"{name} {now:.2f}% is more than {SLACK} under its floor {floor:.1f}%")
    if "--raise" in argv:
        raised = dict(floors)
        for name, (n, c) in per.items():
            now = math.floor(pct(n, c) * 10) / 10
            raised[name] = max(raised.get(name, 0.0), now)
        body = "# crate\tfloor (line %, only rises: scripts/coverage-floors.py --raise)\n"
        body += "".join(f"{k}\t{v:.1f}\n" for k, v in sorted(raised.items()))
        floors_path.write_text(body)
    for p in problems:
        print(f"coverage: {p}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
