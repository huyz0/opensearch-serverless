# `_cat/shards` from the index records

## Serves

The stock compatibility sweep (2026-12-02): ops scripts and people check `_cat/shards` for each shard's state and placement. It answered 404.

## Change

- `GET /_cat/shards` and `GET /_cat/shards/{index}` draw a row for each live shard (`IndexRouting::live_of`, so an index laid out in units lists its live units) of the indices the name stands for, resolved as `_cat/indices` resolves it: a name, a comma list, a trailing-`*` prefix under the shared 1,000-match cap, an alias's members; the bare form is `*`.
- Columns: `index` (`i`, `idx`), `shard` (`s`, `sh`), `prirep` (`p`, `pr`, `primaryOrReplica`), always `p`, `state` (`st`), always `STARTED`, `docs` (`d`, `dc`) and `store` (`sto`). The default columns are `index shard prirep state`, which read only the descriptors.
- `store` is the sum of the file lengths the shard's live commit manifest records, a register GET a shard, four at a time, read only when `h` names it, a glob matches it or `s` sorts by it, and drawn as `_cat/indices` draws a size (`bytes` checked only when drawn). A shard that has published nothing is 0; one whose register does not read or parse is `null`.
- Past 100 shards a request drawing or sorting by `store` is 400 `too_many_shards` before any commit is read; past 5,000 rows (the largest `_list` page) any request is 400 `too_many_shards`.
- `docs` is the live document count the shard's live commit manifest records ([ADR 0111](../../adr/0111-a-commit-manifest-carries-its-live-document-count.md)), read by the same register GET as `store` (one read fills both), only when `h` names it, a glob matches it or `s` sorts by it. A shard that has published nothing is 0; a manifest that records no count, or one that does not read, is `null`. The default columns stay four (stock's default adds `docs` and `store`; here the shard reads are opt-in).
- `ip` and `node` are not drawn. The owning writer could be read from each shard's head, but it names the node that writes the shard, not the readers that serve it; left for a later change if asked for.
- With security on, both routes are `all_access`, as `_cat/indices` is.

Decided by two design reviews and a tie-break, 2 of 3: rows from the records alone, every shard a started primary, since there is no replica and a shard nobody writes is still served from its blobs (`_cluster/health` counts it active, so the two agree); the per-shard read only on request and bounded as `_cat/indices`' size columns are. The rejected design read every shard's head on each default call to draw `state` as `UNASSIGNED` for a dormant shard, which would show an idle index as broken while health reports it green. No switch: the old answer was a 404, and the default call costs what `_cat/indices` costs.

## Acceptance criteria

- AC-1: the default columns draw `index shard prirep state` a live shard, `p` and `STARTED`, from a pattern's LIST and a descriptor GET a matched index, with no shard read; `h` aliases, `s`, `v` and `format=json` work; a missing name is 404; an unknown parameter is 400.
- AC-2: `store` draws each shard's recorded bytes, `null` for a register that does not parse, in `bytes` units or stock's size form; a sort by `store` reads the sizes; an unknown unit is 400; the reads cost a GET a shard (budget `cat.shards_store.requests`).
- AC-3: past 100 shards a `store` request is refused after the descriptor reads alone; past 5,000 rows any request is refused.
- AC-4: `docs` draws each shard's recorded live count (`null` for a manifest that records none, 0 for a shard that published nothing) under `docs`, `d` and `dc`; a sort by it reads the counts; drawing it with `store` makes the GETs `store` alone makes; the default columns read no shard.

## Tests

`crates/node/tests/it/cat_shards.rs` (AC-1 to AC-4); `crates/coordinator/tests/it/cat.rs` (the table's names, aliases and size sort).

## S3 request budget

Default columns: one LIST a pattern and one descriptor GET an index, as `_cat/indices`. With `store`: one GET a shard more, at most 100, four in flight: a second dependent round, accepted because it is asked for and bounded. Nothing runs while no one asks.

## CPU and memory

One 1 MiB descriptor buffer and, with `store`, four 1 MiB commit buffers, each reserved against the request-body pool. At most 5,000 rows.

## Risks

A script that reads `docs`, `ip` or `node` by position from stock's default eight columns sees four; one that names `ip` or `node` with `h` sees them left out (`docs` is served when named).
