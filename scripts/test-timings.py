#!/usr/bin/env python3
"""Summarize a retained gate/nextest log; these timings are never evidence reuse.

  python3 scripts/test-timings.py target/gate.log

Test durations are process wall time, not CPU, and overlap under nextest.
Partial/failed logs are useful but do not establish a successful qualification.
"""
import argparse
import pathlib
import re

ANSI = re.compile(r"\x1b\[[0-9;]*m")
RESULT = re.compile(
    r"\b(?:(?:TRY (\d+) )?(PASS|FAIL|TIMEOUT|XFAIL|ABORT|SIG[A-Z]+|LEAK|TMT|FL\+LK|LKFAIL)"
    r"|(?:FLAKY|FLKY-FL) (\d+)/\d+)\s+\[\s*([\d.]+)s\]\s+"
    r"(?:\[[\d/]+\]\s+)?\(\s*(?:\d+/\d+|─+)\)\s+(\S+)\s+(.+)"
)


def summarize(text, limit=15):
    text = ANSI.sub("", text)
    rows = {}
    for line in text.splitlines():
        if match := RESULT.search(line):
            attempt, status, flaky, seconds, binary, name = match.groups()
            attempts = rows.setdefault((binary, name), {})
            attempt = int(attempt or flaky or 1)
            # Final-summary repetition is the same attempt; retain earlier
            # failures and their cost when a later attempt passes.
            attempts.setdefault(attempt, (float(seconds), status or "FLAKY"))
    lines = ["test-timings: observed process wall time (overlaps; NOT CPU or qualification)"]
    for line in text.splitlines():
        if "Finished `" in line or re.search(r"\bSummary \[", line):
            lines.append(line.strip())
    if not rows:
        lines.append("No nextest result rows found; no per-test timing conclusion.")
        return lines
    lines.append(f"Observed {len(rows)} distinct test results; slowest {min(limit, len(rows))}:")
    ordered = sorted(rows.items(), key=lambda row: sum(value[0] for value in row[1].values()), reverse=True)
    for (binary, name), attempts in ordered[:limit]:
        seconds = sum(value[0] for value in attempts.values())
        statuses = ",".join(value[1] for _, value in sorted(attempts.items()))
        lines.append(f"{seconds:9.3f}s {statuses:7} {binary} {name} (observed attempts={len(attempts)})")
    if not re.search(r"\bSummary \[", text):
        lines.append("No nextest completion summary: this log is partial.")
    return lines


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=pathlib.Path)
    parser.add_argument("--limit", type=int, default=15)
    args = parser.parse_args()
    if args.limit < 1:
        parser.error("--limit must be positive")
    print("\n".join(summarize(args.log.read_text(encoding="utf-8", errors="replace"), args.limit)))


if __name__ == "__main__":
    main()
