# A node serves `GET /{index}` and the index settings reads

## Serves

OpenSearch compatibility: `GET /{index}`, `GET /{index}/_settings` and `GET /{index}/_settings/{name}` had no route on a Rust node (405), though the Java shell serves them (`IndexAdminHandler`, `IndexDescriptorRendering`). Clients read an index's settings back this way, and `PUT /{index}/_settings` could not be checked.

## Change

`oss-node`'s index admin gains `index_route::get`, ported from the shell's rendering:

- The settings an index has: `index.number_of_shards` (the declared count when the index has a unit layout, with `index.serverless.shard_mode`), `index.number_of_replicas` `0`, `index.uuid`, `index.provided_name`, `index.creation_date` and `index.version.created` when recorded, then every setting stored in the descriptor, each value as a string.
- Written as core's `Settings.toXContent` writes them: sorted and nested by their dotted names (the shell writes them flat under `index`), flat with `flat_settings=true`, and with `include_defaults=true` a `defaults` object holding the registered index settings the index does not set.
- `{name}` is a comma list of names, with or without `index.`, a trailing `*` matching a prefix; a settings read leaves out an index none of whose settings match, as core does.
- `GET /{index}` answers `aliases` (each alias the descriptor names, checked against the alias's record, as the shell does), `mappings` and `settings`.
- `{index}` is a comma list of names: an absent one is 404 as the mapping read answers; a wildcard or `_all` is 501 (no listing on this read yet); at most 100 names.
- The security rows: `GET /{index}` needs `indices:admin/get`; `GET /{index}/_settings/{name}` needs `all_access`, as `/{index}/_settings` does.

Not here: `GET /_settings`, wildcards, the core defaults stock prints with `include_defaults`.

## Acceptance criteria

- AC-1: `GET /a/_settings` of an index created with 2 shards, `refresh_interval` `5s` and `index.priority` `3` answers exactly `{"a":{"settings":{"index":{creation_date, number_of_replicas "0", number_of_shards "2", priority "3", provided_name, refresh_interval "5s", uuid}}}}`, sorted, and reads the descriptor once.
- AC-2: `/_settings/number_of_*,index.priority?flat_settings=true` answers only those keys flat; a name matching nothing answers `{}`.
- AC-3: `GET /a?flat_settings=true` answers `aliases`, `mappings` (the stored mapping) and `settings`, in that order.
- AC-4: `GET /a,b/_settings/uuid` answers both indices in order; an absent name is 404 naming it; `a*` is 501.
- AC-5: `include_defaults=true` adds `defaults` holding a registered index setting the index does not set.
- AC-6: every registered route has a security row.

## Test plan

AC-1 to AC-5: `crates/node/tests/server/index_route/get_index.rs`, all five failing with the routes unregistered. AC-6: `every_registered_route_has_an_action_row`, which failed until the rows were added.

## S3 request budget

One descriptor GET a named index (the read a mapping read makes); `GET /{index}` one register GET more for each alias the descriptor names. No LIST.

## Switch

None: a read with no request beyond the one the shell's makes, and no change for any other route.

## Risks

- `version.created` is left out when the descriptor records 0, as this node's creates do; a client reading it finds nothing (the shell does the same).
- The nesting of a key that is also the start of another (`a` and `a.b`) writes both flat, which is not pinned to core's choice for that case.
