# Spec: `filter` and `parameters` in a SQL request body

Stock applies `filter` (a query DSL ANDed to the statement) and `parameters` (values for `?` placeholders). Here both were never read, so a request carrying either answered rows the caller had excluded (compat report SQL-3, a silent difference).

## Acceptance criteria

- AC-1: a request body with a non-null `filter` is refused with a 400 `UnsupportedOperationException` naming the key, before any search runs; a null `filter` runs as before. `parameters` is served ([sql-parameters](../sql-parameters/SPEC.md)).

## Cost

None: the refusal is decided from the body before the planner runs.

## Not covered

Applying `filter` (it needs the query DSL merged into the planner's search) stays refused until built.
