# Run EBS mode

How to configure nodes, the cluster and an index so that the index keeps its data on node disks. There are two ways to run it: `ebs` indices beside `hybrid` ones in an ordinary cluster (most deployments), or a cluster where every index is `ebs` and the registers live on the state role. The design behind each step is in [EBS mode design](design.md); every setting is listed in [EBS settings](settings.md). On Kubernetes, the operator's [EBS mode guide](https://huyz0.github.io/opensearch-serverless-operator/guides/ebs-mode) does these steps for you.

## What a fleet needs

- **Three zones or more.** Quorum log peers and copies are spread across zones: the writer plus two peers in two other zones. With exactly three zones, losing one leaves writes running on degraded epochs (see [Failures and limits](failures.md)); a fourth zone avoids that.
- **A disk per node that outlives the process.** An EBS volume (gp3 or better), a persistent disk, or a local disk you are ready to lose with the node. It holds the node's copies, its quorum log replica and, on a state node, the state role's log and snapshots.
- **Every node on a build that serves `ebs`.** A node advertises the capability in its lease. Turning the mode on, creating an `ebs` index and taking a new writer head are refused while any live node lacks it, so roll the whole fleet first.
- **An object store, still.** With the default register backends the bucket keeps every register (names, descriptors, heads, commits, leases); with all four on the state role it still keeps the cluster settings and the formation record.

## Ebs indices in an ordinary cluster

### 1. Each node

Node-local values, read at start: in `opensearch.yml`, as `-E key=value`, or as the legacy variable ([Configure a node](https://github.com/huyz0/opensearch-serverless/blob/main/docs/how-to/node-settings.md)).

```yaml
# opensearch.yml
serverless.node.local_copy_dir: /data/local-copies     # on the persistent volume
serverless.node.local_copy_bytes: 500000000000         # what the copies may take, at least 1 MiB
serverless.node.local_copy_max_extents: 100000         # the default
node.attr.zone: us-east-1a                             # the node's zone, as in stock
```

The zone can also be passed as `-Enode.attr.zone=us-east-1a`. The legacy variable `OSS_NODE_ATTR_ZONE` still works, with a deprecation warning.

A node without a local copy directory holds no copies and keeps no quorum log replica. A node without a zone cannot be placed: bulks fail with "too few holders confirmed".

### 2. The cluster

Persisted cluster settings, through `PUT /_cluster/settings`. Four are **read at start**: set them, then restart (or roll) every node once.

```json
PUT /_cluster/settings
{
  "persistent": {
    "cluster.routing.allocation.awareness.attributes": "zone",
    "serverless.copies.holder.enabled": true,
    "serverless.wal.node_log.quorum.replica.enabled": true,
    "serverless.wal.node_log.quorum.enabled": true
  }
}
```

| Setting | Why |
|---|---|
| `cluster.routing.allocation.awareness.attributes: zone` | copies and quorum log peers are placed by zone |
| `serverless.copies.holder.enabled` | each node keeps copies of other nodes' commits (read at start) |
| `serverless.wal.node_log.quorum.replica.enabled` | each node keeps quorum log replicas for its peers (read at start) |
| `serverless.wal.node_log.quorum.enabled` | writers log `ebs` shards to the quorum log (read at start) |

Once every node runs with them, turn the mode on. This one is dynamic:

```json
PUT /_cluster/settings
{"persistent": {"serverless.storage.ebs.enabled": true}}
```

It is refused while a live node lacks the `ebs` capability. Turning it off later refuses new `ebs` indices; existing ones keep being served, but their lost copies are no longer repaired, so leave it on while any exists.

### 3. The index

```json
PUT /orders
{
  "settings": {
    "index.serverless.storage.mode": "ebs",
    "index.serverless.bucket": "off"
  }
}
```

The mode is set at create only, and an `ebs` index is never in a shared bucket. An index can ask for more copies than the cluster's default with `index.serverless.copies.min` (the cluster default is `serverless.copies.min`, 2, never fewer on an `ebs` index), or keep warm spares with `index.serverless.copies.spare`. To move an existing index between modes, reindex it into a new one.

**The middle option.** A `hybrid` index created with `"index.serverless.write_log": "quorum"` acknowledges writes on the quorum log, so it gets the same millisecond acknowledgements, while the bucket still keeps every published segment and no copies are made. It needs the two quorum log settings of step 2 but not `serverless.storage.ebs.enabled`.

## A cluster where every index is `ebs`

Set the same node settings on every node (in `opensearch.yml` or with `-E`), in addition to step 1:

```yaml
serverless.state.profile: ebs                 # every register backend on the state role
serverless.state.voters: "1=state-a@state-a.internal:9300,2=state-b@state-b.internal:9300,3=state-c@state-c.internal:9300"
serverless.state.enabled: true                # only on the voters
```

- **Voters** are one, three or five nodes, named by node id (`id=node_id@host:port`), each with an address so they are reached while no lease names them; put them in three zones. A voter keeps its Raft log and snapshots under `state/` in the local copy directory, or in `serverless.state.dir`. Other nodes list the same voters and run no replica.
- **What the profile does.** Index names and descriptors, node leases, shard heads and commits all live on the state role. A create that names no mode makes an `ebs` index; `hybrid` from a request or a template is refused (400), and every restore is refused (501) until a restore onto node disks exists. `serverless.storage.ebs.enabled` is stored on at the first start and cannot be turned off, nor can copy confirmations or the quorum log.
- **No cluster settings to write first.** With shards on the state role, `serverless.copies.holder.enabled`, `serverless.wal.node_log.quorum.replica.enabled` and `serverless.wal.node_log.quorum.enabled` default to true, so a new bucket forms with only the node settings above. The first start stores them, with `serverless.storage.ebs.enabled`, in the cluster settings. A value already in the cluster settings wins, so a cluster that turned the quorum log off refuses to start. Every node needs a local copy directory; one without is refused, naming the setting.
- **The choice is recorded.** The first node to start records the backends; a node set otherwise refuses to start. Changing a backend means a new cluster.
- **Membership.** Pick a discovery provider with the cluster setting `serverless.membership.provider` (read at start): `seeds` with stock `discovery.seed_hosts`, or `kubernetes`. The root group's members are changed with `PUT /_serverless/state/members`; `GET` shows voters, learners and any change in flight.
- **Back up the state role.** `serverless.state.backup.enabled: true` with `serverless.state.backup.store` (`fs` or `s3`) and its location; without it the state role's registers have no copy outside the voters.

## Check it

| Ask | It tells you |
|---|---|
| `GET /_cluster/health` | `yellow` while a shard waits for copies, a lost node's shards wait for repair, or a writer's quorum epoch has both peers in one zone; `red` when a repair found no copy of a shard's commit anywhere. The answer adds `ebs_indices_present`, and a scoped one gives each index's `storage_mode` |
| `GET /_nodes/_local/stats/serverless_copies` | the copy gate, holder answers, repairs, spares, sheds, garbage collection and scrub counters |
| `GET /_nodes/_local/stats/serverless_quorum_log` | the writer's and the replica's quorum log: appends, rolls, degraded epochs, journal size |
| `GET /_nodes/_local/stats/serverless_cost` | cross-zone bytes by action, disk operations, register calls: the inputs of [the cost example](../../ebs-cost.md) |
| `GET /_serverless/drain` | whether this node still holds shards nobody else keeps |

## Day two

- **Remove a node:** `POST /_serverless/drain`, then poll `GET /_serverless/drain` until `drained` is true, then stop it. A draining node also leaves other writers' write logs: they stop picking it and roll their open epochs off it within about `roll_after_seconds` (30 s). While any of those epochs is still open, the status shows `"waiting": {"quorum": n}`. If it stays there, a writer has no replacement in a third zone: add a node to the draining node's zone first. A holder that stops without draining is repaired from the survivors after its lease lapses and the grace passes.
- **Replace a lost disk:** start the node with an empty directory; it copies from peers as it is asked to hold shards. The lost node's shards are repaired meanwhile.
- **Narrow the repair window:** `index.serverless.copies.min: 3`, or `index.serverless.copies.spare: 1` for a best-effort warm spare.
- **Catch silent corruption:** set `serverless.copies.scrub.bytes_per_second` to re-read pinned files and repair a bad one from a peer.
- **Snapshots:** a take of an `ebs` index is off by default because it puts the segment bytes in the bucket; turn it on with `serverless.snapshots.take.ebs.enabled`. Each blob is uploaded once, and later takes skip what is already there. A restore of such a snapshot works only into a `hybrid` index (`"index_settings": {"index.serverless.storage.mode": "hybrid"}`); restoring into `ebs` is not built.
