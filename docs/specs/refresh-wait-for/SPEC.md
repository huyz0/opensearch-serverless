# `refresh=wait_for` is not a forced refresh

## Serves

Stock-compat gap P-09: `?refresh=wait_for` was read as `true`, so every item said `"forced_refresh": true`. The server answers `forced_refresh` only for `refresh=true` (an immediate refresh); `wait_for` waits for a refresh to make the write visible and leaves the field out.

## Change

- `wait_for` on `_doc`, `_create`, `_update` and `_bulk` refreshes the shards written exactly as `true` does ([node-refresh-wait](../node-refresh-wait/SPEC.md): the wait for the search nodes, a publish only when that does not confirm), so the write is visible when the answer is sent, which is what `wait_for` promises. The response leaves `forced_refresh` out.
- `true` and the empty value are unchanged.

## S3 request budget

None added or removed: `wait_for` costs what `refresh=true` costs. A real "wait for the next scheduled refresh" would save the confirmed wait's search-node round trip, but this engine has no scheduled refresh that a write could wait on without forcing one, so it is not built.

## Acceptance criteria

- AC-1: a bulk with `wait_for` refreshes each shard it wrote and no item says `forced_refresh`; `true` still does.
- AC-2: through the node, `_bulk` and `_doc` with `wait_for` answer without `forced_refresh`; `true` answers with it.

## Not covered

Waiting for the next refresh without forcing one; `wait_for` on `_update_by_query`, `_delete_by_query` and `_reindex` (their `refresh` is a plain flag).
