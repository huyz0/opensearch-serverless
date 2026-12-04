# Spec: the mapping's root `_meta`

Dashboards' saved-object migrations write `_meta.migrationMappingPropertyHashes` through create and put-mapping, and Beats and ECS templates carry a `_meta`. A root `_meta` was refused as an unsupported root option (compat report M-20).

## Acceptance criteria

- AC-1: a root `_meta` object is accepted at create and on `PUT /{index}/_mapping`, kept as written and echoed by `GET /{index}/_mapping`.
- AC-2: a merge that sets `_meta` replaces it, as `DocumentMapper.merge` does; one that sets none keeps it; it reads back from a stored descriptor.
- AC-3: a `_meta` that is not an object is a mapper parsing error, not an unsupported one.

## Cost

No request of its own; the object rides in the mapping text, which is already bounded (`MAX_MAPPING_BYTES`).

## Not covered

The wording of the AC-3 refusal is from the plugin source as remembered, not recorded. A `_meta` inside a field (already served as `meta`) is unchanged; `_source`, `_field_names`, `_size` and `dynamic_date_formats` stay refused.
