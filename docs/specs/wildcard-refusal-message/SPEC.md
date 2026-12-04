# A wildcard or `_all` index name says an alias is needed

## Serves

Stock-client compatibility sweep, headline finding 1 (G-40, G-42). A pattern such as `logs-*` or `_all` in the path of a search or mapping read was answered `404 no such index [logs-*]`, which reads like a missing index.

## Change

- The `index_not_found_exception` for a name holding `*` or `?`, or equal to `_all`, keeps its status, type and meta and its reason gains: `wildcard and _all index expressions are not supported by this node, use an alias`. Applies to search and to the routes that share the document routes' not-found answer (mapping, settings, get).
- Not changed: patterns stay refused ([compatibility](../../compatibility.md): expanding one needs a LIST priced like a PUT on every request). No pattern is expanded and no request is added.

## Acceptance criteria

- AC-1: `GET /log*/_mapping` answers 404 `index_not_found_exception` whose reason names aliases; a plain missing name's reason does not.
- AC-2: the search path builds the same reason for a pattern and `_all`, and the plain reason otherwise (unit test).

## Test plan

`crates/node/tests/server/index_route/mapping_get.rs` and a unit test in `crates/node/src/search_open.rs`; each fails first on the old text.

## S3 request budget

Unchanged: the text of an error already raised.

## Switch

None: no behaviour changes but the message.

## Risks

- A client matching on the exact reason text `no such index [x*]` sees the suffix; the status and type are unchanged.
