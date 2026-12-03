# Dashboards request parameters

## Serves

URL parameters OpenSearch Dashboards sends that were refused as unrecognized: creating an index pattern calls `_field_caps?fields=*&ignore_unavailable=true&allow_no_indices=false`, and the legacy search strategy calls `_msearch?ignore_throttled=true`. Both failed with `contains unrecognized parameter`.

## Change

`RestFieldCapabilitiesAction` and `RestMultiSearchAction` read `IndicesOptions.fromRequest` at OpenSearch 3.10.0:

- `_field_caps` takes `allow_no_indices` and `expand_wildcards`. `allow_no_indices=false` answers 404 `index_not_found_exception` "no such index [null]" when `ignore_unavailable` leaves no index, as `IndexNameExpressionResolver` does. A value other than `true` or `false` is refused. `expand_wildcards` changes nothing, since a pattern is refused.
- `_msearch` takes `ignore_throttled`, `allow_no_indices` and `expand_wildcards` without effect: no index is throttled, and an item's pattern is refused.
- An `_msearch` header (`MultiSearchRequest.readMultiLineFormat`) reads `preference`, `routing` and `search_type` with `nodeStringValue`, so a number or a boolean is its text, and `index` with `nodeStringArrayValue`, so an array of names is their list. Dashboards' legacy search sends `"preference": <session number>`.

## Acceptance criteria

- AC-1: `_field_caps` with `allow_no_indices=false` answers as before while an index remains, 404 once none does, and refuses a value that is not a boolean.
- AC-2: `_msearch` answers with `ignore_throttled`, `allow_no_indices` and `expand_wildcards` as without them.
- AC-3: an `_msearch` header's `preference`, `routing` and `search_type` may be any scalar, read as its text (`nodeStringValue`), as Dashboards sends its session's `preference` as a number, and its `index` an array of names, read as their comma list (`nodeStringArrayValue`); an object, or an array holding one, is still refused as not supported.

## Test plan

`crates/node/tests/it/search_several.rs` (AC-1), `crates/node/tests/it/search_url_params.rs` (AC-2).

## S3 request budget

None: parameters read from the URL. LIST 0, HEAD 0, PUT 0, GET 0.

## Memory and CPU

None beyond reading the parameters.

## Switch

None: the parameters were refused before.

## Risks

`allow_no_indices` on `_msearch` is not applied to an item that names only missing indexes with `ignore_unavailable`.
