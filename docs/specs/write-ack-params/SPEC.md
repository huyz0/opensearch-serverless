# The write APIs accept `timeout` and `wait_for_active_shards`

## Serves

Stock-client compatibility sweep, REST gaps G-01 to G-03. The legacy Java high-level client sends `timeout=1m` on every bulk, index, update and delete, and other clients send `wait_for_active_shards`; the routes answered 400 for both.

## Change

- `_bulk`, `PUT|POST /{index}/_doc[/{id}]`, `/_create/{id}`, `DELETE /{index}/_doc/{id}` and `POST /{index}/_update/{id}` read `timeout` and `wait_for_active_shards`, check their syntax as stock does, and act on neither.
- `timeout` is a time value (`5m`, `1m`, `500ms`, `0`, `-1`). `wait_for_active_shards` is `all`, `default` or a whole number from 0; anything else is 400 `illegal_argument_exception`.
- Why no effect: a shard has one writer and the object store is the durability, so every write is acknowledged by the one active copy; a write never waits for a copy count and never times out waiting for one. A count above 1 would make stock wait on replicas; here it is accepted because the answer's `_shards` already reports one copy.
- Not changed: `_bulk`'s `_source*` parameters, `lang` on update, `preference` and `stored_fields` on get; each changes the answer and needs its own change.

## Acceptance criteria

- AC-1: `_bulk` with `timeout=1m&wait_for_active_shards=1` applies its items and answers as it does without them.
- AC-2: an index, a create, a delete and an update accept both parameters and answer as without them.
- AC-3: `wait_for_active_shards` of `all`, `default`, `0` and `3` is accepted; `maybe` and `-1` are 400 `illegal_argument_exception`, on `_bulk` and on a single-document write.
- AC-4: `timeout` of `5m`, `500ms`, `0` and `-1` is accepted; `soon` and `5` are 400 `illegal_argument_exception`.

## Test plan

`crates/node/tests/server/bulk_route.rs` and `doc_route.rs` and `update_route.rs`, over a real server socket: each fails first with 400 "unrecognized parameter". A unit test in `doc_route/write_params.rs` holds the grammar (AC-3, AC-4).

## S3 request budget

Unchanged: the parameters are read from the URL and change nothing the write does.

## Switch

None: the behaviour is stock's, and ignoring a count the node cannot act on has no downside.

## Risks

- A client that sets `wait_for_active_shards=all` expecting replicas gets an acknowledgement from the one copy: the same as an index with no replicas, which `number_of_replicas` already reads back.
