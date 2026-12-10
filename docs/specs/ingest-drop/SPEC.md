# Ingest `drop`

## Serves

Stock-compat report: the `drop` processor, which ends a document's pipeline run so the document is not indexed. It is meant to be conditional, so it follows [ingest-if](../ingest-if/SPEC.md).

## Change

- `drop` takes no option of its own (the common `tag`, `description`, `if`, `ignore_failure`, `on_failure` apply). Run, it stops the run at once: no later processor runs, no `on_failure` runs, and a pipeline that called this one (the `pipeline` processor), the `foreach` it sits in and the handler it sits in all stop too.
- `Pipeline::run`, `run_with` and `run_in` answer `Err(ingest::DROPPED)` for a dropped document, which is not a failure; callers that know drops test for that text.
- `_bulk` answers a dropped item as the server does: `result` `noop`, status 200, `_version` -3, `_shards` total 0, no `_seq_no` or `_primary_term` (a negative sequence number is left out); the id is the item's, or `auto-generated` when it gave none. A single `PUT|POST /{index}/_doc` answers the same item with status 200. Nothing is written.
- `_simulate` writes a dropped document as `null` in `docs`.

## Acceptance criteria

- AC-1: a dropped document ends the run: no later processor, no `on_failure`.
- AC-2: a drop inside a called pipeline, an `on_failure` handler or a `foreach` drops the document.
- AC-3: `drop` takes no option of its own; the common options are accepted.
- AC-4: a `drop` with an `if` drops only the documents the condition picks.
- AC-5: a dropped bulk item is a `noop` at version -3 with no sequence number, `auto-generated` for a missing id, and is not applied.
- AC-6: through the node, a bulk item and a single write answer noop, nothing is stored, and `_simulate` writes `null`.

## Not covered

A `drop` on the `final_pipeline` of an index runs as any other (the first dropped pipeline ends the item, the second does not run).
