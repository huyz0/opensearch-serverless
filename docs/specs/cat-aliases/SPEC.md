# `_cat/aliases/{name}` draws a named alias

## Serves

The stock compatibility sweep (2026-12-02): `_cat/aliases/{name}` answered 400 "no handler found". People and scripts check an alias's members and write index with it.

## Change

`oss-node`'s alias routes gain `GET /_cat/aliases/{name}`: one row a member of the alias, sorted by index, under stock's columns `alias index filter routing.index routing.search is_write_index` and their aliases (`RestAliasAction`), with `h`, `s`, `format` and `v`. `filter` and the routings are `-`, as an alias here carries none; `is_write_index` is `true` or `false` when the alias names a write index and `-` when it does not. A name that is no alias, or a data stream, answers an empty table. `GET /_cat/aliases` with no name is refused with 501, as `GET /_alias` is: every alias would need a listing.

No switch: the old answer was a refusal, and the route makes the one register read `GET /_alias/{name}` makes.

## Acceptance criteria

- AC-1: over REST, `_cat/aliases/{name}` draws a row a member with the write flag, takes `h`, `s` and `format`, answers an empty table for an unknown name, and the bare route is 501.

## Tests

`crates/node/tests/server/alias_route.rs` over a real server socket and the emulator.

## S3 request budget

One register GET of the alias's descriptor, as `GET /_alias/{name}` makes. The bare route makes none.

## Risks

**Differs:** the bare `_cat/aliases` is refused (a listing a request); wildcard names are refused as on every alias route. With security on, the route needs `all_access`, as every `_cat` route does.
