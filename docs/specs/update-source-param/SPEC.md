# Spec: `_source` and `lang` on the update API

`POST /{index}/_update/{id}` took neither `_source*` nor `lang` and refused them as unknown parameters (compat report G-03).

## Acceptance criteria

- AC-1: with `_source`, `_source_includes` or `_source_excludes`, the answer of a write carries `get` with `_seq_no`, `_primary_term`, `found:true` and, unless `_source=false`, the new document's `_source` filtered as a get filters it; without them the answer has no `get`.
- AC-2: `lang` is accepted and has no effect (the script's own `lang` decides).

## Cost

No request of its own: the source is the one the write already holds, echoed once from memory.

## Not covered

A noop update and a `_bulk` update item carry no `get` (the `_bulk` URL still refuses `_source*`); an update that deletes has none either. `timeout` and `wait_for_active_shards` are served already.
