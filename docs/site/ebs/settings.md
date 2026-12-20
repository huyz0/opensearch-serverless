# EBS settings

Every setting EBS mode reads, where it is set and its default. Operational knobs are persisted cluster or index settings, set through the settings API; only node-local values (the disk, the zone, the state role's own replica) are node settings. The defaults here are the code's, as the [Settings reference](site:generated/settings.md) reads them from the declarations when the site is built; where the two differ, the reference wins.

**Where each kind is set:**

- **Node**: `opensearch.yml`, `-E key=value`, or the legacy `OSS_*` variable, read at start ([Configure a node](https://github.com/huyz0/opensearch-serverless/blob/main/docs/how-to/node-settings.md)).
- **Cluster, read at start**: `PUT /_cluster/settings`, taking effect when each node next starts.
- **Cluster, dynamic**: `PUT /_cluster/settings`, followed by running nodes at their next settings read.
- **Index**: at create, and for dynamic ones `PUT /{index}/_settings`. An index value overrides the cluster's.

## Node

| Setting | Default | What it does |
|---|---|---|
| `serverless.node.local_copy_dir` (`OSS_LOCAL_COPY_DIR`) | none | The directory of this node's copies and quorum log replica, on a disk that outlives the process. Without it the node holds nothing |
| `serverless.node.local_copy_bytes` (`OSS_LOCAL_COPY_BYTES`) | 0 | Bytes the copies may take; at least 1 MiB when a directory is set |
| `serverless.node.local_copy_max_extents` (`OSS_LOCAL_COPY_MAX_EXTENTS`) | 100,000 | Most file ranges the copies may hold |
| `node.attr.zone` (legacy `OSS_NODE_ATTR_ZONE`) | none | The node's zone, named in its lease. Stock's key, in `opensearch.yml` or `-E`; with `cluster.routing.allocation.awareness.attributes` naming another attribute first, `node.attr.<that>` |

## Cluster: turning the mode on

| Setting | Kind | Default | What it does |
|---|---|---|---|
| `cluster.routing.allocation.awareness.attributes` | read at start | unset | Set to `zone`: copies and peers are placed by zone (stock key) |
| `serverless.copies.holder.enabled` | read at start | false (true with shards on the state role) | The node keeps copies of other writers' commits |
| `serverless.wal.node_log.quorum.replica.enabled` | read at start | false (true with shards on the state role) | The node keeps quorum log replicas for its peers |
| `serverless.wal.node_log.quorum.enabled` | read at start | false (true with shards on the state role) | Writers log `ebs` shards (and `write_log: quorum` indices) to the quorum log |
| `serverless.storage.ebs.enabled` | dynamic | false | A create may make an `ebs` index. Refused while a live node lacks the capability; off refuses new ones and keeps serving existing ones, but stops repairing them |

## Index

| Setting | Kind | Default | What it does |
|---|---|---|---|
| `index.serverless.storage.mode` | create only | `hybrid` | `ebs` keeps the index's writes and segments on node disks; needs `index.serverless.bucket: off` |
| `index.serverless.write_log` | create only | `s3` | `quorum` acknowledges a `hybrid` index's writes on the quorum log; the bucket still keeps its segments |
| `index.serverless.copies.min` | dynamic | the cluster's | Copies a commit needs, the writer's included; never under 2 on an `ebs` index |
| `index.serverless.copies.spare` | dynamic | the cluster's | Best-effort warm spares beyond the rule, 0 to 2 |
| `index.serverless.copies.publish_gate` | dynamic | the cluster's | `off`, `observe` or `enforce`; an `ebs` index always enforces |

## Cluster: copies

| Setting | Kind | Default | What it does |
|---|---|---|---|
| `serverless.copies.min` | dynamic | 2 | Copies a commit needs, 1 to 8 |
| `serverless.copies.min_zones` | dynamic | 2 | Zones those copies span; the count of forced awareness values wins when set. While `serverless.storage.ebs.enabled` is on, an update leaving it under 2 is refused |
| `serverless.copies.max` | dynamic | 8 | Cap on any index's count; under 2 is refused while `serverless.storage.ebs.enabled` is on |
| `serverless.copies.spare` | dynamic | 0 | Warm spares, 0 to 2 |
| `serverless.copies.publish_gate` | dynamic | `off` | The gate for `hybrid` indices that keep copies: `off`, `observe`, `enforce` |
| `serverless.copies.confirm_timeout_millis` | dynamic | 10,000 | The longest one commit's confirmations may take |
| `serverless.copies.confirm.workers`, `.queue` | read at start | 4, 64 | The holder lane for writers' asks |
| `serverless.copies.confirm.bulk_workers`, `.bulk_queue` | read at start | 2, 64 | A separate lane for drain and repair asks |
| `serverless.copies.peer_reads` | dynamic | `off` | `copies` or `read_through` for `hybrid` reads; `ebs` shards read from holders whatever it says |
| `serverless.copies.peer_reads.workers`, `.queue` | read at start | 2, 32 | The lane that serves peers' reads |
| `serverless.copies.repair`, `.repair.give_up_millis` | dynamic | `off`, 1 h | Best-effort repair of `hybrid` copies; `ebs` shards are always repaired and never given up while `serverless.storage.ebs.enabled` is on |
| `serverless.copies.shed_idle.enabled`, `shed_idle_after_millis` | dynamic | true, 10 min | Shed copies nobody asked for past the high disk watermark; an `ebs` copy only after another holder confirms |
| `serverless.copies.gc.interval_millis` | dynamic | 5 min | How often a holder lets go of deleted indices' copies; 0 off |
| `serverless.copies.scrub.bytes_per_second` | dynamic | 0 (off) | Checksum scrub of pinned files, repairing from a peer |
| `indices.recovery.max_bytes_per_sec` | dynamic | 128mb | Paces a node's own copies (stock key; stock's default is 40mb) |
| `indices.replication.max_bytes_per_sec` | dynamic | the recovery rate | Paces holder copies (stock key) |
| `cluster.routing.allocation.node_concurrent_outgoing_recoveries` | dynamic | 8 | Shards a drain asks about at once (stock key; stock's default is 2) |
| `cluster.routing.allocation.unassigned.node_left.delayed_timeout` | dynamic | 1m | The grace after a lost holder's lease runs out before its shards are repaired (stock key) |
| `index.unassigned.node_left.delayed_timeout` | dynamic | unset | Lengthens that grace for one index's shards (stock key) |
| `cluster.routing.allocation.disk.watermark.*` | dynamic | stock's | The disk class a node reports in its lease (stock keys) |

## Cluster: quorum write log

All under `serverless.wal.node_log.quorum.`.

| Setting | Kind | Default | What it does |
|---|---|---|---|
| `window_micros` | dynamic | 0 | Group-commit window; 0 sends once no append is in flight |
| `ack_timeout_millis` | dynamic | 2,000 | An append past it has an unknown outcome |
| `max_unknown` | dynamic | 8 | Unknown outcomes in a row that end the epoch |
| `lag_entries` | dynamic | 4,096 | How far a peer may lag and still count as caught up |
| `seal_timeout_millis` | dynamic | 5,000 | Seal calls when an epoch is closed |
| `roll_after_seconds` | dynamic | 30 | Roll to a new epoch without a peer that stays behind; 0 never |
| `publish_on_roll` | dynamic | true | Publish every shard at once after a roll past a failing peer |
| `degraded_zones` | dynamic | true | With a zone lost, open on two peers in the one other zone instead of refusing writes |
| `max_unpublished_millis` | dynamic | 10 min | A shard holding unpublished records longer answers 429 |
| `max_unpublished_bytes` | dynamic | 16 GiB | Node-wide bound on unpublished bytes; 429 past it |
| `replica.max_bytes` | read at start | 64 GiB | The replica journal's cap on each node |
| `replica.workers`, `replica.queue` | read at start | 16, 32 | The replica's action lane |

`index.translog.durability: async` is accepted on an `ebs` index and acknowledged as `request` is, after the quorum: never less durable than stock, only slower.

## Cluster: snapshots

| Setting | Kind | Default | What it does |
|---|---|---|---|
| `serverless.snapshots.take.ebs.enabled` | dynamic | false | A snapshot take may include `ebs` indices, uploading each blob once |
| `serverless.snapshots.take.ebs.max_upload_bytes` | dynamic | 64 GiB | The most one take may upload; past it the take is refused before any PUT |

## Node: the state role

Node settings, the same on every node unless marked; read at start. The full list, with ticks, queues, splits and snapshots, is in the [Settings reference](site:generated/settings.md) under `serverless.state.`.

| Setting | Default | What it does |
|---|---|---|
| `serverless.state.profile` | empty | `ebs` defaults all four backends below to `group` |
| `serverless.state.backend` | `blob` | Plugin registers on the state role |
| `serverless.state.metadata.backend` | `blob` | Index names, descriptors, aliases, tombstones on the state role |
| `serverless.state.membership.backend` | `blob` | Node leases on the state role; every voter needs an address |
| `serverless.state.shards.backend` | `blob` | Shard heads and commits on the state role; every index is then `ebs`, and copy confirmations and the quorum log default to on and are stored at the first start |
| `serverless.state.enabled` | false | Run a replica on this node (voters only) |
| `serverless.state.voters` | empty | `id=node_id`, comma separated: one, three or five; `@host:port` after each is required when leases are on the state role |
| `serverless.state.join`, `serverless.state.id` | empty, 0 | A new replica joining a running group by seed, with its own voter id |
| `serverless.state.dir` | `state/` in the local copy directory | The replica's log and snapshots, on a volume that outlives the node |
| `serverless.state.membership.source` | `register` | `platform` adds Kubernetes pods to the root group's wanted members |
| `serverless.state.quiesce_ticks` | 30 | Ticks before an idle data group goes quiet; 0 never |
| `serverless.state.snapshot_log_bytes` | 16 MiB | A replica snapshots once its log holds this much |
| `serverless.state.backup.enabled` | false | The root group's leader backs up every group |
| `serverless.state.backup.store` | empty | `fs` (`backup.fs.location`) or `s3` (`backup.s3.endpoint`, `.bucket`, `.region`, `.base_path`) |
| `serverless.state.backup.interval_millis`, `.keep` | 15 min, 24 | How often, and how many sets are kept |
| `serverless.state.backup.restore_set` | 0 | A set to restore a new voter from |

## Cluster, read at start: discovery

| Setting | Default | What it does |
|---|---|---|
| `serverless.membership.provider` | `s3-lease` | `seeds` (with stock `discovery.seed_hosts`), `kubernetes` or `plugin:<id>` |
