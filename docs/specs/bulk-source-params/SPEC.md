# Spec: `_source` parameters on `_bulk`

Stock `_bulk` takes `_source`, `_source_includes` and `_source_excludes` to return the updated document of each `update` item as `get`. They were refused as unrecognized parameters (compat report G-01).

## Acceptance criteria

- AC-1: `_source=false` is accepted on `_bulk` and changes nothing: no item carries `get`, as before.
- AC-2: `_source=true` or any other `_source` value, `_source_includes` and `_source_excludes` are refused with a 400 `illegal_argument_exception` that names `_source` and says a bulk does not return documents, before any item runs.

## Cost

None for AC-1. The refusal is the scalable subset: a returned source is held until the response is written, so a bulk's memory would grow with the documents it updates (a merged source can exceed the request's own size). The update API returns it for one document.

## Not covered

Returning `get` from a bulk update item; the `_source` key inside an item's own update body is still skipped as before.
