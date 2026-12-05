# `_mget` answers many document gets in one request

## Serves

The stock compatibility sweep (2026-12-02): opensearch-py's `mget`, opensearch-js's `mget` and the Python and JavaScript bulk helpers' reads send `_mget`. It answered 405 on `/_mget` and 400 on `/{index}/_mget`.

## Change

- `oss-node` gains `mget_route`: `GET|POST /_mget` and `GET|POST /{index}/_mget` read a `docs` array (`_index`, `_id`, `routing` or `_routing`, and `_source` as `true`, `false`, a string, an array or `{includes, excludes}`) or an `ids` array under the path's index, as `MultiGetRequest#add` does, and answer `{"docs":[...]}` with each document as the document get answers it, and a failure (a missing index, a missing routing) as `{"_index","_id","error"}` in its place.
- The URL parameters `realtime`, `refresh`, `routing`, `_source`, `_source_includes` and `_source_excludes` apply to every document that does not set its own; `preference` is taken and changes nothing.
- An empty request, a document with no index or no id, and more than 10,000 documents are refused with 400, the first three with stock's `action_request_validation_exception` words. The body is read to at most 1 MiB, its growth reserved first.
- Each document is one get of its shard's owner (`GetService::fetch`, shared with the document get), so a multi get costs what its gets cost. The routes register with the get routes, on a node built with both the reader and writer features.
- With security on, each requested name and resolved alias target needs unrestricted `indices:data/read/mget`; denied or restricted batches fail in full ([security-multi-get](../security-multi-get/SPEC.md)).

No switch: the old behaviour was a refusal, and a multi get makes the requests the same gets would.

## Acceptance criteria

- AC-1: a `docs` multi get answers each document in order as a get does, with its own `_source` filter, `found: false` for a missing id, and an `error` naming `index_not_found_exception` for a missing index.
- AC-2: an `ids` multi get under `/{index}/_mget` answers each id, the URL's `_source_excludes` applied to each.
- AC-3: no documents, a document with no index, a document with no id, a bad `_source` and more than 10,000 documents are refused with 400.
- AC-4: with security on, `/_mget` and `/{index}/_mget` check the exact mget action on every requested name and alias target before any fetch. DLS/FLS/masking and unverifiable resolution are explicit refusals.
- AC-5: with `refresh=true`, each shard the items name is refreshed once, however many of its documents are asked for.

## Tests

`crates/node/tests/server/get_route.rs` over a real server socket and the emulator; `mget_route`'s unit tests for the body; `security_authz`'s unit tests for the rule.

## S3 request budget

The gets': one get of each document's shard, as a document get of it makes. Nothing for the request itself.

## Risks

The gets run one after another; a multi get of documents held by many owners waits on each in turn. Running them side by side is a later change.
