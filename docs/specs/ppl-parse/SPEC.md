# PPL, slice 5: parse

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md), order of work item 5. Builds on [ppl-eval](../ppl-eval/SPEC.md). The reference is the recorded `ppl-parse` (stock 3.10.0): `source=compat-sql | parse name '(?<first>.)(?<rest>.*)' | fields first, rest`.

## Change

`parse <field> '<pattern>'` adds one string column for each named group `(?<name>...)` of the pattern, taken from the first match in the field's text. It runs in memory over the rows the search returns, like `eval`, so it adds no request and no `script` key; the body reads only the one field. A row where the pattern does not match gets the empty string in every group; a row whose field is missing or not text gets null. The pattern is the regex crate's syntax, which is linear time: a pattern it cannot compile (back-references, look-around), one over 1,024 bytes or 1 MiB compiled, one with no named group, and a group name that is not a letter followed by letters and digits are each a 400. A parsed name cannot yet be used by a later `where`, `sort` or `stats`: it is refused as an unknown field, as an `eval` name is.

## Acceptance criteria

- AC-1: `ppl-parse` gives stock's rows and schema over the recorded documents (`crates/query/tests/it/recorded_ppl.rs`, `LATER` now empty).
- AC-2: the body is the plain select's with the one source field in `_source` and no `script` key (`crates/query/tests/it/ppl_parse.rs`).
- AC-3: a non-matching row gives empty strings, a null field gives null, and a second `parse` adds its groups after the first's.
- AC-4: the unsupported patterns above and a parsed name in `where` are a 400 and no search runs.

## S3 request budget

Unchanged: a statement costs the search it pushes.

## Switch

None. These statements were 400s.

## Risks

- Java regex has features the regex crate lacks; those patterns are refused rather than answered differently.
- The empty string for a non-matching row follows the plugin's documented behaviour, asserted here but not recorded (the recorded corpus has only matching rows).
