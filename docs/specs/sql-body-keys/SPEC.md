# Spec: `filter` and `parameters` in a SQL request body

Stock applies `filter` (a query DSL ANDed to the statement) and `parameters` (values for `?` placeholders). Here both were never read, so a request carrying either answered rows the caller had excluded (compat report SQL-3, a silent difference).

## Acceptance criteria

- AC-1: a request body with a `filter` that is not an object is refused 400 before any search runs; a null `filter` runs as before. `parameters` ([sql-parameters](../sql-parameters/SPEC.md)) and `filter` ([sql-filter](../sql-filter/SPEC.md)) are served.

## Cost

None: the refusal is decided from the body before the planner runs.

## Not covered

Both keys are served now; this spec keeps the refusal of an unreadable one.
