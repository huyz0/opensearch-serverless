# `_cat/nodeattrs` and pending tasks

## Serves

Stock compatibility for `GET /_cat/nodeattrs` (`RestNodeAttrsAction`), `GET /_cat/pending_tasks` (cat `RestPendingClusterTasksAction`) and `GET /_cluster/pending_tasks` (admin `RestPendingClusterTasksAction`), at 3.10.0. Operators and monitoring tools read them to see node attributes, such as the zone that allocation awareness uses, and the cluster manager's queue. Each answered 400 "no handler found". None of them makes a store request.

## Change

- `_cat/nodeattrs` draws one row for each attribute of each live node, from the leases this node already holds. Stock's columns are `node`, `id`, `pid`, `host`, `ip`, `port`, `attr` and `value`. The defaults are `node`, `host`, `ip`, `attr` and `value`, and stock's aliases apply (`name`, `nodeId`, `p`, `h`, `i`, `po`, `attr.name`, `attr.value`). The one attribute a lease carries is `zone`, so a node with no zone has no row.
  - `pid` is drawn for the answering node only, and is empty for the others.
  - `id` is the full node id, as `_cat/nodes` draws it.
- `_cat/pending_tasks` has stock's columns (`insertOrder`, `timeInQueue`, `priority`, `source`, aliased `o`, `t`, `p`, `s`) and no rows. `_cluster/pending_tasks` answers `{"tasks":[]}`. There is no cluster manager, and so no queue of cluster state updates: an index change is a compare-and-swap on its register, made by the node that asked for it.
- With security on, `_cat/nodeattrs` is the nodes info action (`cluster:monitor/nodes/info`), as `_cat/nodes` and `_cat/thread_pool` are, and both pending tasks routes are stock's `cluster:monitor/task`.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: with two live nodes, `n1` in zone `az1` and `n2` with no zone, `GET /_cat/nodeattrs?v` answers the header `node host ip attr value` and one row, `n1 10.0.0.1 10.0.0.1 zone az1`. It makes no store request.
- AC-2: `h=name,nodeId,pid,po,attr.name,attr.value&format=json` draws the columns by alias, with the full node id, the answering node's pid, an empty pid for another node, and port `9300`.
- AC-4: with security on, `_cat/nodeattrs` is `cluster:monitor/nodes/info` and the pending tasks routes are `cluster:monitor/task`.
- AC-3: `GET /_cat/pending_tasks?v` answers the header `insertOrder timeInQueue priority source` and no rows. `GET /_cluster/pending_tasks` answers `{"tasks":[]}`. Neither makes a store request.

## Test plan

`crates/node/tests/it/cat_nodeattrs_pending.rs`, over the cluster route rig with fake leases.

## S3 request budget

None. The leases come from the membership's last refresh.

## CPU and memory

One row for each live node, bounded by the cluster's nodes.
