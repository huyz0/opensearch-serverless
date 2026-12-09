# Spec: LTR stock stats routes

Compat gap (report, LTR): the stock plugin's `_ltr/_cachestats` and node stats routes were absent. Probed on the stock 3.10.0 `opensearch-ltr` plugin (zip from the OpenSearch distribution build, run beside job-scheduler). Stock serves `GET /_plugins/_ltr/stats[/{stat}]` and `GET /_plugins/_ltr/{node}/stats[/{stat}]`, and the legacy `GET /_ltr/_cachestats` (on the `_ltr` root only). `/_ltr/_stats` and `/_plugins/_ltr/_stats` are not stock routes: they stay as an extension (spec ltr AC-14) and answer as before.

## Decision

Serve the stock routes, node-local (one node answers, no fan-out), in the recorded shapes:

- Stats: `{_nodes, cluster_name, stores?, status?, nodes}`. `stores` and `status` appear when no stat is named or they are; `nodes.<id>` carries `cache` and the request counts, or `{}` when only cluster stats are named. `{stat}` is a comma list. `{node}` is `_local`, `_all` or a comma list of ids; an id that is not this node gives `_nodes.total` 0 and `nodes` `{}`, with the cluster stats still answered. An unknown stat is 400 `request [<path>] contains unrecognized stat: [x] -> did you mean [x]?`.
- `_cachestats`: `{_nodes, cluster_name, all, stores, nodes.<id>.{name, hostname, stats}}`, `all`, each store and the node's `stats` holding `total`, `features`, `featuresets` and `models` as `{ram, count}`; `stores` lists only stores with something cached.

## Acceptance criteria

- AC-1: `_cachestats` answers empty `stores` when nothing is cached, and the cached model counted under `all`, its store (by index name) and the node.
- AC-2: `/_plugins/_ltr/stats` answers the stock cluster stats, node cache and request counts; a stat list names only those.
- AC-3: a node filter of this node's id, `_local`, `_all` or a list holding it answers this node; another id answers zero nodes with the cluster stats.
- AC-4: an unknown stat is 400 with the plugin's text.

## Gaps

- `cluster_name` is `opensearch` and `hostname` is the node id: this node has neither a cluster name nor a hostname in the LTR service.
- Several unknown stats in one request name only the first.
- `ram` is the bytes the cache charges, not the JVM's measure.
- A store named `stats` is read as the stats route on `/_plugins/_ltr/stats`, and `GET /_plugins/_ltr/stats/{_model|_featureset|_feature}` as a stat name (400): the stock plugin has the same overlap. `GET /_ltr/_cachestats` shadows a store named `_cachestats`. A featureset, model or feature named `stats` is still reached by its own routes (tested).
- The node filter understands `_local`, `_all` and ids only; names, wildcards and `_master` read as another node.
- Cost: the default `/stats` answer reads the store registry's marker and two markers a store, as `_stats` does (ltr spec, point 5); `stats/cache`, `stats/status` and `_cachestats` read nothing from the store (tested).
- Security: no authorization row exists, so these routes need `all_access` like every LTR route; stock gates them on its own stats action.

