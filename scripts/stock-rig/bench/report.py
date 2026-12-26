"""Percentiles and the table the bench prints.

A row is one (index, node the client talks to) pair. A row the rig cannot run
yet is printed with the reason instead of numbers, so the table always has its
four rows and says what is missing.
"""

COLUMNS = (
    ("index", 8),
    ("via", 6),
    ("docs", 8),
    ("index docs/s", 13),
    ("search p50 ms", 14),
    ("search p99 ms", 14),
    ("qps", 8),
    ("errors", 6),
    ("answers", 12),
)


def percentile(samples, p):
    """The nearest-rank `p`th percentile (0 < p <= 100) of `samples`: the
    smallest sample with at least p% of the samples at or below it."""
    if not samples:
        raise ValueError("no samples")
    if not 0 < p <= 100:
        raise ValueError(f"percentile {p} outside (0, 100]")
    ordered = sorted(samples)
    rank = -(-p * len(ordered) // 100)  # ceil without floats for integer p
    return ordered[max(1, int(rank)) - 1]


class Row:
    """One measured or skipped row."""

    def __init__(self, index, via):
        self.index = index
        self.via = via
        self.skipped = None
        self.docs = None
        self.docs_per_s = None
        self.p50_ms = None
        self.p99_ms = None
        self.qps = None
        self.answers = None
        self.errors = None
        self.s3_index = None
        self.s3_search = None

    def skip(self, why):
        self.skipped = why
        return self

    def cells(self):
        if self.skipped:
            return [self.index, self.via] + ["-"] * (len(COLUMNS) - 2)

        def num(v, fmt):
            return "-" if v is None else format(v, fmt)

        return [
            self.index,
            self.via,
            num(self.docs, ","),
            num(self.docs_per_s, ",.0f"),
            num(self.p50_ms, ".1f"),
            num(self.p99_ms, ".1f"),
            num(self.qps, ",.0f"),
            num(self.errors, ","),
            self.answers or "-",
        ]


def table(rows, header_lines=()):
    """The printed table: header lines, the columns, then a note per skipped row."""
    out = list(header_lines)
    widths = [max(w, len(name)) for name, w in COLUMNS]
    cells = [r.cells() for r in rows]
    for line in cells:
        widths = [max(w, len(c)) for w, c in zip(widths, line)]
    out.append("  ".join(name.ljust(w) for (name, _), w in zip(COLUMNS, widths)).rstrip())
    out.append("  ".join("-" * w for w in widths))
    for line in cells:
        out.append("  ".join(c.ljust(w) for c, w in zip(line, widths)).rstrip())
    for r in rows:
        if r.skipped:
            out.append(f"{r.index} via {r.via}: not run: {r.skipped}")
    return "\n".join(out)
