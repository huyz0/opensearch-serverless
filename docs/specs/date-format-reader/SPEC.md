# Spec: range bounds on a date field with a pattern format

A date field whose `format` is a `java.time` pattern can be created and indexed ([date-format-patterns](../date-format-patterns/SPEC.md)), but every query on it was refused. This reads the field's format for its range and term bounds (compat report M-27).

## Acceptance criteria

- AC-1: a `range` or `term` bound on such a field is read in the field's formats, in order, when the query names no `format`; a bound the field's pattern reads with a `time_zone` is read in that zone unless the pattern carries its own offset; date math after `||` applies to it.
- AC-2: an `lt`/`lte` bound (and `gt`) rounds up a time field the pattern lacks to its largest value, as the round-up parser does; `now` bounds and a query's own `format` are read as before.
- AC-3: a bound that no format of the field reads is 400 `parse_exception` `failed to parse date field [text] with format [the field's format]`.
- AC-4: sorting by the field and `exists` work; the parts that would print the field in the default format instead of its pattern (aggregations, `docvalue_fields`, `fields`, `stored_fields`, `_source` filters, `script_fields`, `highlight`, `collapse`, `suggest`) refuse it with a typed 400 or 501 naming `format`.

## Cost

No request of its own. A bound converts once per query; an index without a pattern date field pays nothing.

## Not covered

Printing the field's values in its pattern (aggregation keys, `fields`, `docvalue_fields`) and `query_string` or `match` on its text are not served here. A field whose list holds only default and epoch formats stays unsupported as before. A bound that a default or epoch format of the list reads first is read by the default reader (ISO round-up), not the pattern.
