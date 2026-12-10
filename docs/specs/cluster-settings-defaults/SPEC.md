# Cluster settings `include_defaults`

## Serves

Stock-compat report: `GET /_cluster/settings?include_defaults=true` answered an empty `defaults` block, so a client reading a default (Dashboards, the Java clients' `getSetting`) found nothing.

## Change

- `defaults` lists every node-scope setting this node declares (its registry and the loaded plugins' declarations, the same set `GET /_cluster/settings/_describe` describes) that the register does not hold, with its default as a string: booleans and numbers as written, text and choices as given (an empty default is `""`). The ISM plugin defaults keep their list-valued form.
- `flat_settings` flattens it as it does `persistent`; without `include_defaults` there is no `defaults` block.
- It reads declared metadata and the one register read the settings read already: no extra store request. The response is charged to the request-body pool before it is built.

## Differs

`defaults` lists this node's settings, not stock's (which has hundreds of `cluster.*`, `indices.*` and `thread_pool.*` keys with no meaning here).

## Acceptance criteria

- AC-1: with `include_defaults`, `defaults` lists declared settings with their string defaults, nested by dotted name or flat.
- AC-2: a declared setting the register holds is in `persistent` and not in `defaults`.
- AC-3: without `include_defaults` there is no `defaults` block.

## Tests

`crates/node/tests/cluster_routes/defaults.rs`.
