# `_cat/count`

## Serves

Stock compatibility for `GET /_cat/count/{index}`, which ops scripts and the clients' `cat.count` helpers call. The stock-compatibility sweep listed it as missing and cheap: it is the count `_count` already answers, drawn as a table.

## Change

- `GET /_cat/count/{index}` answers stock's one-row table (`RestCountAction` in `rest/action/cat`): `epoch` (`t`, `time`), `timestamp` (`ts`, `hms`, `hhmmss`) and `count` (`dc`, `docs.count`, `docsCount`), taking `h`, `s`, `v` and `format` as the other cat tables do, and of the URL parameters only stock's: the `q` family (`q`, `df`, `default_operator`, `analyzer`, `analyze_wildcard`, `lenient`). An unknown column or sort key is refused before the count runs.
- The count is the one `/{index}/_count` answers for the same request: the same targets, aliases, security scope, `q` family, `min_score` and query body, over one shard, several or several indices. A failure answers as `_count`'s does.
- `GET /_cat/count` without an index is refused as `/_count` without one is (400; 403 with security on, as its scope needs an index).
- The route is served where the coordinator role is, as the other cat tables are.

## Acceptance criteria

- AC-1: `_cat/count/{index}` draws the count `_count` answers over one shard, several shards and several indices, and `q` narrows it as on `_count`.
- AC-2: the row is `epoch timestamp count` in stock's names and aliases, with `v`, `h`, `s` and `format=json`; an unknown sort key is 400, and so is a parameter stock's cat count does not take.
- AC-3: `_count` answers as before over one shard and several; a query that does not parse answers as on `_count`; a missing index is 404 and `_cat/count` without an index is 400.

## Test plan

`crates/node/tests/it/cat_count.rs` (AC-1 to AC-3), `crates/coordinator/tests/it/cat.rs` (AC-2).

## S3 request budget

The same as `_count` for the same request: the table is drawn from the count in memory.

## CPU and memory

One short row drawn after the count. The count's own path is unchanged except that its answer is built as bytes before it is written.

## Risks

- `_count`'s answer path was refactored to return bytes. Its tests in the server suite cover it, and `cat_count.rs` checks `_count` still answers.
