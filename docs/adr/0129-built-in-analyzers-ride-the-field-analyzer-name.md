# 0129: Built-in analyzers ride the field's analyzer name

**Status:** Accepted after three independent reviews, 2026-12-05. Each reviewer was briefed with the code and the options, not the author's choice.

## Context

`keyword`, `whitespace`, `simple` and `stop` on a text field were refused. Terms live in segments shared with the Java shell, so the analyzer that indexes must equal the one that searches. ADR 0053 already carries a pinned analyzer's name from the mapping to the writer and to `text_query`.

## Decision

1. A built-in name is carried by the same `analyzer` parameter and the reader's `Field.analyzer` that a pin uses; the analyzers are built from one function (`oss_doc::lucene::builtin`) on both sides, natively and without the WASM `Analyze` trait.
2. The writer picks the field's built-in analyzer in the index loop; `text_query` does the same, the single chokepoint every analysing query reaches.
3. Every path that already refuses a pinned field (multi-term queries, highlight, suggest, intervals, more_like_this) refuses these fields too, by the same `Field.analyzer` check.
4. A differing `search_analyzer` is refused at mapping time. The fast ingest plan declines any field whose `analyzer` is not its default, so it never indexes these with the standard analyzer.
5. Reviewers: one chose a new first-class field parameter, one chose the pin machinery; the tie-break took the pin's carrying route without its settings, descriptor or WASM gates.

## Consequences

No setting, descriptor or request change. Language analyzers and `normalize` for multi-term queries are later slices.
