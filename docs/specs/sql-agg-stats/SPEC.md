# SQL and PPL distinct counts, variances and deviations

`count(DISTINCT f)` (SQL), `dc(f)` and `distinct_count(f)` (PPL), and `var_samp`, `var_pop`, `variance`, `stddev_samp`, `stddev_pop`, `stddev` (both) as the stock plugin answers them (stock 3.10.0 recorded in `fixtures/sql`).

## Acceptance criteria

- AC-1: a distinct count is a `cardinality` aggregation (a text field with a keyword sub-field counts that sub-field), typed `long` (PPL `bigint`); its SQL column is `count(distinct f)`, PPL's is the call as written.
- AC-2: a variance or deviation is an `extended_stats` aggregation with `sigma` 2.0, typed `double`, reading the member its function names (`variance` and `stddev` are the population ones); it is null for no value, and for the sampling ones with one value.
- AC-3: both work beside other aggregates, with `GROUP BY`/`by`, `HAVING` and `ORDER BY` as the others do.
- AC-4: two `count(distinct ...)` in one SQL statement, `count(distinct *)` and a variance of a non-number are refused 400 (stock answers the first two from its legacy engine, with other names and types).

Cardinality is approximate above the engine's precision threshold, as in stock.
