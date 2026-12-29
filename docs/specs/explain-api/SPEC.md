# `_explain`

## Serves

Stock compatibility for `GET|POST /{index}/_explain/{id}` (`client.explain`): how one document scores against a query, or why it does not match. The stock-compatibility sweep listed it as missing and cheap. Two independent design reviews both chose to explain the document itself on the shard its id routes to, opened on this node as a routed search opens it, with no new transport action. Composing it from a search (`bool` of the query and an `ids` filter) was rejected because it cannot explain a document that does not match, and its explanation would have to be unwrapped by string.

## Change

- `/{index}/_explain/{id}` with a body of `query` alone, or `q` and its family, answers `{"_index","_id","matched","explanation"}`. The explanation is the one a search with `explain` gives the same document; a document that does not match is explained too, with `matched: false`.
- The shard is the one a write of the document routes to: the id, or `routing`, each as one value (a comma is part of the value), through the index's unit layout or its legacy routing with its partition. It is opened on this node as a routed search opens it, through the same search admission. The document is the live root found by its `_id` term, never a nested object's document. Writes acknowledged but not yet published are seen, as a search sees them.
- A document that does not exist answers 404 `{"_index","_id","matched":false}`.
- A query whose explanation this node does not give as stock does is refused as a search with `explain` refuses it (400, "explain of ... is not supported by this node yet"), and a knn query too. Another body key, or a name that resolves to several indices, is 400.
- The route is authorised as `indices:data/read/explain` on its index. With document-level security the request is refused 403 with security_exception: its scoring explanation would use unfiltered corpus statistics ([action scopes](../security-action-scopes/SPEC.md)).

## Acceptance criteria

- AC-1: a matching document on a three-shard index answers 200, `matched: true`, and the `explanation` a search with `explain: true` gives that document.
- AC-2: a document that does not match answers 200, `matched: false`, with an explanation of value 0.
- AC-3: `q` explains as a body query does, GET as POST, and `routing` finds a document routed by it.
- AC-4: a missing document answers 404 `{"_index","_id","matched":false}`; a missing index 404.
- AC-5: a range query is refused by name and a body key other than `query` is 400.
- AC-6: on a three-shard index opened cold, a document on every shard (shard 0 among them) and one whose id holds a comma is explained; a routed document of a partitioned index is found by its routing.
- AC-7: under document-level security, explain is refused 403 with security_exception for visible and hidden documents, with no explanation or corpus statistics returned.

## Test plan

`crates/node/tests/it/explain_api.rs` (AC-1 to AC-6), `crates/node/tests/server/boot_security_dls.rs` (AC-7).

## S3 request budget

One shard open, the same as a routed search of that shard, with the plan's descriptor read carried into the open: none when it is open, as a search's. The `_id` lookup and the explanation read the pages the open shard already reads.

## CPU and memory

One `_id` lookup and one document explained, against the query's clauses. 64 KiB is charged to the request pool before the explanation is built.

## Required routing

The [document read contract](../core-document-reads/SPEC.md) covers the
400 `routing_missing_exception` response when a mapping requires routing.
