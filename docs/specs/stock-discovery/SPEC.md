# A node answers the discovery calls stock clients make first

## Serves

The stock compatibility sweep (2026-12-02): opensearch-py, opensearch-js, Dashboards, Logstash, Data Prepper, Fluent Bit and Beats read `GET /` before anything else, and send `error_trace` on any call. Both were refused: `GET /` answered 400 "no handler found", and `error_trace` was an unrecognized parameter on every route.

## Change

- `oss-node` gains `info_route`: `GET /` answers `MainResponse`'s body (`name`, `cluster_name`, `cluster_uuid`, `version` with `distribution`, `number`, `build_type`, `build_hash`, `build_date`, `build_snapshot`, `lucene_version`, `minimum_wire_compatibility_version`, `minimum_index_compatibility_version`, and `tagline`), rendered once at start; `HEAD /` answers 200 with no body. `Assembled::with_info` registers both, and a booted node calls it with its node id and cluster name.
- The version is the one the Java shell builds on and the fixtures were recorded from, 3.10.0; `build_hash` is the lease's build version (`oss-rust/<crate version>`), and `cluster_uuid` is stock's `_na_`, since no cluster manager is ever elected.
- A missing index answers stock's `IndexNotFoundException` everywhere: 404 `index_not_found_exception`, "no such index [<name>]", with `index`, `resource.id`, `resource.type` and `index_uuid`. The routes that resolve names through `oss-coordinator` (delete, alias, rollover, snapshot take) and the node's own refusals (mapping, point in time, `_cat/indices`, health) answered `index_not_found` "no such index: <name>" with no index fields, the Java shell's words, while the document and search routes already answered stock's. `Refusal` gains the index it names, and `route_util::refused` draws the stock body from it.
- `oss-rest` takes `error_trace` on every route, as it takes `pretty` and `human`, and adds nothing to the answer: stock adds a Java stack trace, and there is none.

No switch: the old behaviour was a refusal, and the new one adds no store request and no work beyond copying a fixed body.

## Acceptance criteria

- AC-1: `GET /` answers 200 with every key of stock's body, the node's name and cluster name, `version.number` 3.10.0 and `distribution` `opensearch`.
- AC-2: `HEAD /` answers 200 with an empty body.
- AC-3: `error_trace=true` on any route is accepted and changes nothing in the answer.
- AC-4: `GET /` and `HEAD /` send no request to the store.
- AC-5: a missing index on `DELETE /{index}`, `GET /{index}/_mapping`, a point in time, `_cat/indices/{index}` and `/_cluster/health/{index}` answers 404 `index_not_found_exception` "no such index [<name>]" with `"index":"<name>"`; a missing pattern, list member or alias target in name resolution is the same exception naming it.

## Tests

`crates/node/tests/cluster_routes.rs` over a real server socket and the emulator; `info_route`'s unit test for the body's keys.

## S3 request budget

None: the body is fixed at start.

## Risks

A client that gates features on the version number sees 3.10.0 and may send a request this node refuses; the refusal names the parameter, as any other refusal does.
