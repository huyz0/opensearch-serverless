# A node answers the discovery calls stock clients make first

## Serves

The stock compatibility sweep (2026-12-02): opensearch-py, opensearch-js, Dashboards, Logstash, Data Prepper, Fluent Bit and Beats read `GET /` before anything else, and send `error_trace` on any call. Both were refused: `GET /` answered 400 "no handler found", and `error_trace` was an unrecognized parameter on every route.

## Change

- `oss-node` gains `info_route`: `GET /` answers `MainResponse`'s body (`name`, `cluster_name`, `cluster_uuid`, `version` with `distribution`, `number`, `build_type`, `build_hash`, `build_date`, `build_snapshot`, `lucene_version`, `minimum_wire_compatibility_version`, `minimum_index_compatibility_version`, and `tagline`), rendered once at start; `HEAD /` answers 200 with no body. `Assembled::with_health` registers both, and a booted node calls it with its node id, cluster name and HTTP address.
- The version is the one the Java shell builds on and the fixtures were recorded from, 3.10.0; `build_hash` is the lease's build version (`oss-rust/<crate version>`), and `cluster_uuid` is stock's `_na_`, since no cluster manager is ever elected.
- A missing index answers stock's `IndexNotFoundException` everywhere: 404 `index_not_found_exception`, "no such index [<name>]", with `index`, `resource.id`, `resource.type` and `index_uuid`. The routes that resolve names through `oss-coordinator` (delete, alias, rollover, snapshot take) and the node's own refusals (mapping, point in time, `_cat/indices`, health) answered `index_not_found` "no such index: <name>" with no index fields, the Java shell's words, while the document and search routes already answered stock's. `Refusal` gains the index it names, and `route_util::refused` draws the stock body from it.
- `oss-node` gains `nodes_route`: `GET /_nodes`, `/_nodes/{node_id}` and `/_nodes/{node_id}/{metric}` answer `NodesInfoResponse`'s body for the live nodes, each with `name`, `transport_address`, `host`, `ip`, `version`, `distribution`, `build_type`, `build_hash`, `roles` and `attributes` (`zone` when known), `transport` when asked, and `http` with its `publish_address` for the asking node alone (a lease carries no HTTP address); one path segment is metrics when every name in it is a stock metric, else node ids (`_all`, `*`, `_local`, an id or a name). `GET /_cat/nodes` draws stock's default columns, with `ip`, `node.role` (stock's letters), `node.roles`, `cluster_manager` `-` and `name`, and `null` for the measures a node does not report. Both read the membership's last refresh. `HealthSource` gains `members`.
- Health looks like stock to a client that waits on it at start (testcontainers, Logstash, Data Prepper): `GET /_cluster/health?wait_for_status=green|yellow` with no index waits on the control-plane status instead of answering 400, the unscoped answer carries the shard counters that are true without reading an index as numbers (the `shard_counts` string is gone), and `_cat/health` draws stock's columns ([node-cluster-routes](../node-cluster-routes/SPEC.md) AC-4, AC-6, AC-8).
- With security on, `GET|HEAD /` is the cluster action `cluster:monitor/main` and the nodes routes `cluster:monitor/nodes/info`, as in stock, where a route with no row would need `all_access`.
- `oss-rest` takes `error_trace` on every route, as it takes `pretty` and `human`, and adds nothing to the answer: stock adds a Java stack trace, and there is none.

No switch: the old behaviour was a refusal, and the new one adds no store request and no work beyond copying a fixed body.

## Acceptance criteria

- AC-1: `GET /` answers 200 with every key of stock's body, the node's name and cluster name, `version.number` 3.10.0 and `distribution` `opensearch`.
- AC-2: `HEAD /` answers 200 with an empty body.
- AC-3: `error_trace=true` on any route is accepted and changes nothing in the answer.
- AC-4: `GET /` and `HEAD /` send no request to the store.
- AC-5: a missing index on `DELETE /{index}`, `GET /{index}/_mapping`, a point in time, `_cat/indices/{index}` and `/_cluster/health/{index}` answers 404 `index_not_found_exception` "no such index [<name>]" with `"index":"<name>"`; a missing pattern, list member or alias target in name resolution is the same exception naming it.
- AC-6: `GET /_nodes` answers every live lease with the keys above, `_nodes` counts and the cluster name, and `http.publish_address` for the asking node only, with the lease's host and the HTTP port when HTTP is bound to every interface.
- AC-7: `/_nodes/_local`, `/_nodes/<id>`, `/_nodes/http` and `/_nodes/_all/http` filter as stock reads the path; a name matching no node answers `total` 0; an unknown metric answers 400 "unrecognized metric".
- AC-8: `GET /_cat/nodes` answers a row a live node with the columns above; `h` and `s` are refused 501 as the other cat tables refuse them; an unreadable membership answers 503 on both routes.
- AC-9: the nodes routes send no request to the store.
- AC-10: an unscoped `wait_for_status` of green or yellow answers 200 at once while the membership reads and 408 when its wait runs out while it does not; the unscoped answer carries numeric `relocating_shards`, `initializing_shards`, `unassigned_shards`, `delayed_unassigned_shards` and `active_shards_percent_as_number`; `_cat/health` has stock's 15 columns, 13 under `ts=false`. Under the copy gate's `enforce`, a writer short of copies makes the status yellow and a wait for green then times out (docs/specs/ebs-settings AC-13).
- AC-11: with security on, `/` needs `cluster:monitor/main` and the nodes routes `cluster:monitor/nodes/info`.
- AC-12: `/_nodes/usage`, `/_nodes/hot_threads`, `/_nodes/reload_secure_settings` and `/_nodes/{node_id}/` any of them are refused with 501 naming `GET /_prometheus/metrics`, rather than read as a node name and answered with an empty list. (`/_nodes/stats` was refused the same way until [node-stats](../node-stats/SPEC.md) served it.)
- AC-13: `_cat/cluster_manager` and `_cat/master` answer stock's one row for a cluster with no elected cluster manager (`id host ip node`, each `-`), with `h`, `v` and `format`, and no store request; with security on they need `cluster:monitor/state`.
- AC-14: `_cat/plugins` answers one row for each built-in plugin the answering node serves now, named by the stock plugin (`component`), its `name` the node as `GET /` names it, `version` the stock version with a fourth part; `id` and `description` drawn only when `h` names them; the answer reads no membership, so its size does not change with the member count; a built-in switched off is not listed; no store request; with security on it needs `cluster:monitor/nodes/info`.

## Tests

`crates/node/tests/it/cluster_routes.rs` and `crates/node/tests/it/nodes_routes.rs` over a real server socket and the emulator; `info_route`'s unit test for the body's keys.

## S3 request budget

None: the info body is fixed at start, and the nodes routes read the membership the node already refreshes. CPU: one pass over the live leases, a few hundred bytes a node.

## Risks

A client that gates features on the version number sees 3.10.0 and may send a request this node refuses; the refusal names the parameter, as any other refusal does.
