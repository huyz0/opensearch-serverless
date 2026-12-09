# Write auto-create

## Serves

Stock-compat report P-01: a write that names an index that does not exist creates it (stock's `action.auto_create_index`, default `true`). Clients and Dashboards plugins that index into a name on first use (`POST /logs-1/_doc`, `_bulk` lines for a new index) got a 404 `index_not_found_exception` here.

## Change

- `PUT/POST /{index}/_doc`, `/{index}/_create` and every `index`, `create` and `update` item of `_bulk` (with or without a default index) that names no index and no alias create the index as a plain `PUT /{index}` would (templates, defaults, the ISM create hook, the lifecycle event), then write. A `delete` item, an item with `require_alias=true`, and `_update`, `_delete_by_query` and reads keep the 404.
- `action.auto_create_index` is a persisted cluster setting, dynamic, read through the cluster register like the other keys: `true` (default), `false`, or comma-separated patterns, each optionally `+` (allow) or `-` (refuse); the first pattern a name matches decides, no match refuses. An empty pattern is refused at the settings update with 400. An item whose name the setting refuses answers the same 404 as before.
- A name a create refuses (an underscore prefix, `.ds-`) is not created and answers the `index_not_found_exception` 404 an item of a bulk always gave (stock answers 400 `invalid_index_name_exception`; this node keeps its 404). A create that fails (an invalid name, a full memory pool) fails that item with the create's own error; a bulk's other items go on. An index created by a concurrent request is used, not an error.
- With security on (a request that carries an identity) a missing index is made only when the caller's roles grant `indices:admin/auto_create` on its name (a system index only to `all_access`); without it the item is 403 `security_exception` and nothing is made. A node with security on and no gate bound makes none (404; no booted node is in that state). The denial is not written to the audit log.
- `POST /{index}/_update/{id}` creates the missing index too, before it looks for the document, as stock does: without an upsert the answer is then the update's own 404 `document_missing_exception`, with `doc_as_upsert` or `upsert` the document is made. A caller with a security identity needs the same grant (AC-9).

Setting is the switch: `action.auto_create_index=false` restores the old behaviour exactly. Default `true`, as stock, because a miss is the only case it changes (a 404 becomes a created index) and the write needed that index to succeed.

## Acceptance criteria

- AC-1: a pattern value parses as stock reads it: `true`, `false`, `+`/`-` patterns, first match decides, no match refuses, an empty pattern is refused.
- AC-2: `POST /new/_doc` and `PUT /new/_create/1` create the index and write the document; the document is searchable.
- AC-3: a `_bulk` that names new indexes (one default index, and per-item indexes) creates each once and applies every item; a `delete` item and a `require_alias` item for a missing index answer 404 and create nothing.
- AC-4: with the setting `false`, or a pattern the name does not match, the write answers 404 `index_not_found_exception` and no index exists afterwards; a `-` pattern before a `+` pattern refuses the first name only.
- AC-5: a settings update with an empty pattern is refused with 400 and changes nothing.
- AC-6: a bulk whose item names an index the writer's target refuses to create fails that item alone with the create's status and exception, and the target is asked once for a name however many items name it (a refused or failed name too); one request makes at most 100 indices, and the 101st name fails its item with 400.
- AC-8: an update of a missing index makes it, then answers 404 `document_missing_exception` without an upsert and 201 with one.
- AC-7: with security on, an administrator (`all_access`) writing to a missing index makes it.
- AC-9: with security on, a write to a missing index is 403 `security_exception` naming `indices:admin/auto_create` for a role without it, makes the index for a role that holds it on the name, is refused for a name no pattern of the role covers, and never makes a system index for a caller without `all_access`.

## Test plan

`crates/coordinator/src/auto_create.rs` (unit), `crates/writer/src/bulk/` tests (AC-6, delete/require_alias), `crates/node/tests/server/boot_auto_create.rs` (AC-2 to AC-5).

## S3 request budget

None for a write to an index that exists: no read is added. A miss pays one create (the requests `PUT /{index}` makes); the names a bulk misses are looked up once each, as before.

## CPU and memory

One `Arc` clone and a pattern match per write request; a create reserves its scratch buffers from the request-body pool beside the bulk's body and gives them back.
