# Legacy `_template` writes

## Serves

Stock-client compatibility sweep, gap G-21 (high impact). Logstash and Beats install their mappings with `PUT /_template/{name}` unless told otherwise, and Dashboards and opensearch-py setup scripts call it too; here it answered 405 `allowed: [GET, HEAD]`.

## Change

`PUT|POST /_template/{name}`, `DELETE /_template/{name}`, and a real `GET|HEAD /_template[/{name}]` when index templates are on. A legacy template is stored in the **composable index-template set** under the reserved name `~legacy~{name}` (a document name may not start with `_`, so a rare prefix is used and the composable PUT refuses names starting with it, so no collision), translated at put and back at get:

- `index_patterns` (string or array; the pre-6 `template` string is read too) becomes `index_patterns`; `order` (default 0) becomes `priority`; `version` is kept; `settings`, `mappings` and `aliases` move under `template`.
- Stored this way, create-time inheritance, the cached snapshot, the template cap and the blob format are the existing ones: no new document kind, no new request, no change to the Java-shared format.
- `GET /_template[/{name}]` answers `{"name":{"order":..,"index_patterns":[..],"settings":..,"mappings":..,"aliases":{},"version":..}}`; a name takes a trailing `*`; a missing name is 404. `_index_template` reads and `_cat/templates` list composable templates only, plus the legacy ones in `_cat/templates` under their own names.
- With index templates off the routes answer as before (a legacy GET of `{}`, writes 405).
- **Differs (scalable subset):** stock merges every matching legacy template by `order`; this node applies the one matching template of highest priority, as for composable templates, so overlapping legacy templates do not merge. A legacy template whose `aliases` is non-empty is refused 501 as a composable one is; an unknown top-level key is a 400 as stock answers; `create=true` refuses an existing name with 400.

## Acceptance criteria

- AC-1: a legacy PUT is acknowledged and a GET of its name answers the legacy shape (`order`, `index_patterns`, `settings`, `mappings`, `aliases`, `version`); HEAD is 200 and 404; a trailing `*` selects by prefix; GET with none stored is `{}` and a named GET 404.
- AC-2: a legacy template is applied at create (its mappings and settings reach the index), the same as a composable one.
- AC-3: DELETE removes it (404 when absent); `create=true` on an existing name is 400; `template` (string) is read as the pattern; a body with no pattern, an unknown key, or non-empty `aliases` is refused.
- AC-4: `_index_template` and `_component_template` reads never list it, and `_cat/templates` lists it under its own name with its order.
- AC-5: a legacy PUT makes exactly the blob requests a composable PUT makes, counted on the emulator's meter.

## Test plan

`crates/node/tests/server/template_legacy.rs` (AC-1, AC-3, AC-4), `crates/node/tests/server/boot_cat_templates.rs` extended or a booted-node test (AC-2), the same file counts a legacy and a composable PUT (AC-5).

## S3 request budget

Same as the composable routes: a put is one marker CAS plus the content PUT; a get is a cached snapshot (one marker GET when stale). Nothing per index or over time; idle zero.

## Switch

None: the routes follow `OSS_INDEX_TEMPLATES` (default on). No measured downside beyond the composable routes'.

## Design note

Alternatives: a third document kind for legacy templates (a format change shared with the Java shell, one more marker and set to read and cap) was rejected as strictly more cost for the same behaviour; storing translated under a reserved name reuses everything and is reversible later.
