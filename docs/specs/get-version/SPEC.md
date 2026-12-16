# Spec: `version` and `version_type` on a document get

Stock `GET|HEAD /{index}/_doc/{id}` and `/_source/{id}` take `version` and `version_type`: a realtime read of a document at another version is a 409. Here both were refused as unrecognized parameters (compat report G-04). `stored_fields` stays refused: reading stored fields is not served by search either.

## Acceptance criteria

- AC-1: with `version` naming the found document's `_version`, the get answers as without it, for `internal` (the default), `external` and `external_gte`.
- AC-2: with another `version`, a found document is 409 `version_conflict_engine_exception`, reason `[<id>]: version conflict, current version [<current>] is different than the one provided [<asked>]`, with `index`, `index_uuid` and `shard`. The same on `_source` and `HEAD`.
- AC-3: a document that is not there is 404 whatever `version` asks, as the engine reads a missing document.
- AC-4: before any read, `version` that is not a number is 400 `illegal_argument_exception`; an unknown `version_type` is 400 `No version type match [..]`; a version `GetRequest.validate` refuses (internal needs more than 0, the others 0 or more, `-3` is any) is 400 `action_request_validation_exception` `Validation Failed: 1: illegal version value [v] for version type [INTERNAL];`.
- AC-5: a `_mget` item with `version` (a number or numeric string) and `version_type` reads as a get does, but a found document of another version is that item's `error` `version_conflict_engine_exception` (same reason, `index`, `index_uuid` and `shard`) and the other items still answer; a missing document is `found: false`; an unknown `version_type` or a `version` that is not a number is 400 for the request.

## Cost

None: the version is compared with the one the read already returns.

## Not covered

`stored_fields`; `version` on a multi-get item; the `If-Match` header as a version. `external_gt` is not a stock `version_type` name here, as on the write routes.
