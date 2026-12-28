# PPL, slice 6: fillnull

## Serves

[ADR 0082](../../adr/0082-sql-and-ppl-are-ported-natively-with-our-own-parser-and-a-pushdown-planner.md), order of work item 5. Builds on [ppl-eval](../ppl-eval/SPEC.md). The references are the recorded `ppl-fillnull-with`, `ppl-fillnull-using` and `ppl-fillnull-value` (stock 3.10.0), which give the same rows for the same fill written three ways.

## Change

`fillnull` replaces a missing or null value of a named field with a constant, in the column's place and with the column's type, over the rows the search returns. Three spellings, as the plugin has them:

- `fillnull with <value> in <field>[, <field>]...`
- `fillnull using <field> = <value>[, <field> = <value>]...`
- `fillnull value=<value> <field> [<field>]...`

A field is a mapped field; a name the mapping lacks is a 400, as in `fields`. The value is a number or a quoted string. A value of the wrong kind for the field (a string for a numeric field, a number for a text one) and the form with no field list, which fills every field, are refused: the first because the plugin's coercion is not recorded, the second because it needs the star expansion this slice does not do. A `fillnull` with `stats`, `dedup` or any other aggregate path is refused. It adds no request and no `script` key.

## Acceptance criteria

- AC-1: the three recorded statements give stock's rows and schema (`crates/query/tests/it/recorded_ppl.rs`, no longer on its `LATER` list).
- AC-2: the body is the plain select's apart from `_source` holding the filled fields, with no `script` key (`crates/query/tests/it/ppl_fillnull.rs`).
- AC-3: a value the field already has is kept, a missing field and a null both take the fill, and the column keeps its mapped type.
- AC-4: an unknown field, a value of the wrong kind, no field list, and a `fillnull` before `stats` or `dedup` are a 400 and no search runs.

## S3 request budget

Unchanged: a statement costs the search it pushes.

## Switch

None. These statements were 400s.

## Risks

- The plugin's coercion of a mismatched value is not recorded, so it is refused rather than guessed.
