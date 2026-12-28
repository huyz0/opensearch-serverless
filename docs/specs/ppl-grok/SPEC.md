# PPL, slice 8: grok

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md). Builds on [ppl-parse](../ppl-parse/SPEC.md). The reference is the recorded `ppl-grok` (stock 3.10.0): `source=compat-sql | grok name '%{WORD:w}' | fields name, w`.

## Change

`grok <field> '<pattern>'` rewrites each `%{NAME:alias}` of the pattern to a named regex group and then runs exactly as `parse` does: in memory over the returned rows, no extra request, no `script` key. `%{NAME}` without an alias matches but adds no column. The built-in names are WORD, INT, NUMBER, NOTSPACE, SPACE, DATA, GREEDYDATA, USERNAME, USER and IPV4; any other name, an unclosed `%{`, and everything `parse` refuses are each a 400.

## Acceptance criteria

- AC-1: `ppl-grok` gives stock's rows and schema (`crates/query/tests/it/recorded_ppl.rs`, `ppl-grok` leaves `LATER`).
- AC-2: an alias-less piece adds no column, several pieces add their columns in order, and a non-matching row gives empty strings (`crates/query/tests/it/ppl_grok.rs`).
- AC-3: an unknown name and an unclosed `%{` are a 400 and no search runs.

## S3 request budget

Unchanged: a statement costs the search it pushes.

## Switch

None. These statements were 400s.

## Risks

- Only the built-in names above exist; the plugin's full pattern library is refused by name rather than answered differently.
- The empty string for a non-matching row follows `parse` and the plugin's documented behaviour, asserted here but not recorded.
