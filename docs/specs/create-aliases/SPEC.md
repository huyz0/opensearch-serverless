# Aliases in the create body

## Serves

Stock-compat report I-14: clients and Dashboards create an index and its alias in one `PUT /{index}` (`{"aliases":{"logs":{}}}`), which was refused with 501.

## Change

- `PUT /{index}` with `aliases` adds the new index to each named alias after the index is made, with the same step `PUT /{index}/_alias/{name}` runs ([alias-routes](../alias-routes/SPEC.md)): a name not yet an alias becomes one; a name that is an alias gains the index as a member. `is_write_index` is read and kept.
- Names are literal (no pattern, comma list, `_all` or reserved prefix) and at most 100 are named; the body is checked before the index exists.
- Cost: the alias steps' own requests for each alias, no LIST. The request reserves three buffers while it adds them, as a rollover's aliases do.
- **Refused before any index is made** (400 `invalid_alias_name_exception`): an alias named as the new index, as an existing index or as a data stream; (400): a second write index on an alias that has one, and an alias body that is not an object. Cost: one read an alias.
- **Refused before any index is made** (501): `filter`, `routing`, `index_routing`, `search_routing` and `is_hidden: true` on an alias, as for the alias routes.
- **Security:** a request with a security identity that names aliases is refused (501) before any index is made: `indices:admin/create` does not cover adding aliases, and the alias permission check is not wired into the create path; create the index, then add the aliases.
- **Differs:** the create and the aliases are not one atomic change. Only a contended alias (another writer keeps changing it) can fail after the index exists; it answers its own status with `index [x] was created but adding it to alias [a] failed: …`; the index stays and the rest of the aliases are not tried. Aliases in an index template (`template.aliases`) are still refused when the template is stored.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: a create adds the index to each alias it names, and `is_write_index` reads back.
- AC-2: a second create joins an alias the first made.
- AC-3: filter, routing, a pattern name and a non-boolean `is_write_index` are refused and make no index.
- AC-5: with security on, a create naming aliases is refused and makes no index.
- AC-4: an alias named as an index, as the new index, or as a second write index is refused and makes no index.

## Test plan

`crates/node/tests/server/rollover_route/create_aliases.rs`, and the unchanged refusals in `crates/node/tests/server/index_route.rs`.

## S3 request budget

Per alias, one read before the create and the requests of one alias add (reservation create or read and swap of the alias, a hint swap of the index, the publish); no LIST; none without `aliases`.

## CPU and memory

Three buffers of `pit_buffer_bytes` reserved from the request-body pool while the aliases are added, released after.
