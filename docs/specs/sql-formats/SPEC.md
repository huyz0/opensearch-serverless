# Spec: SQL and PPL output formats

Compat gap (report, SQL): the `csv` and `raw` formats had never been compared with the stock plugin (the recorded replay read the jdbc answer only). Replaying the recorded `.csv`/`.raw` files of `fixtures/sql` against ours found: `raw` has a header row (names joined by `|`) and ours had none; `csv` and `raw` quote a cell holding the separator (`,` for csv, `|` for raw), a quote or a line break; a map prints as Java prints it (`{zip=111, street=main st}`) and a list as `[a, b]`, not as JSON; `csv` puts a `'` before any cell whose text starts with `=`, `+`, `-` or `@`, numbers included (`'-1`), without quoting it for that; `sanitize=false` turns that off; `format` is case-insensitive; an unknown format is a 400 `IllegalArgumentException` "Failed to create executor due to unknown response format: json" (SQL; PPL answers the same text as a REST `illegal_argument_exception`); PPL alone has `format=viz`.

## Decision

`Format::Raw` writes the header and quotes like csv with `|` as the separator and no formula quote; `Format::Csv` quotes a formula-like cell with `'` without wrapping it in quotes; `Format::CsvUnsanitized` (`sanitize` given as anything but `true`, any case) skips the `'`; maps and lists print Java style (a null inside is `null`); `Format::Viz` (PPL only) writes `data` (each column's values as one array, the columns in statement order), `metadata.fields` (name and mapping type, text printed as `keyword`) , `size`, `status`. The format name is read in any case.

## Acceptance criteria

- AC-1: csv and raw print maps and lists as Java does and quote what they must; csv puts the `'` before a formula-like string or number.
- AC-2: through `_plugins/_sql` csv and raw answer with a header, `format` takes any case, and `sanitize=false` (or any value but `true`) keeps a formula-like cell as it is.
- AC-3: an unknown format, and `viz` for SQL, is stock's 400 with no search; PPL answers the REST error shape.
- AC-4: PPL `format=viz` answers the column-wise form with the mapping type names.
- AC-5: the recorded csv and raw files of every served statement equal ours (header as written, rows in order or as a set), but the listed gaps.

## Gaps

- The legacy engine behind a SQL join, and a `where` stock falls back to it for (`score > 100`), print their own csv columns and no raw header: not copied (listed in `FORMATS_LATER`).
- A map's keys print in the source document's order in stock and sorted here (the answer is parsed into a sorted map); `select *` over a nested object differs in key order only.
- `format=table` is a stock NullPointerException; not copied. The `pretty` parameter is accepted and ignored (stock prints jdbc pretty always; ours is compact JSON with the same content).
