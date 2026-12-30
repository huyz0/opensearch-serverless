# Stock shard fixtures (stock OpenSearch 3.10.0)

| File | What it holds |
|---|---|
| `java-state-0.st` | the `_state/state-0.st` a one-node rig wrote for the primary of a new one-shard index (`ShardStateMetadata`: primary, index uuid `aD1Eh5xSQZGZcK1oTMEpWw`, allocation id `PB1KizYZQBiJ0n86BXmbtA`) |
| `java-retention-leases-1.st` | the `_state/retention-leases-1.st` the replica of a new one-shard, one-replica index wrote on a two-node rig after its first lease sync (`RetentionLeases`: term 1, version 2, the peer-recovery leases of both nodes retaining from 0) |

## Recording

```bash
python3 scripts/stock-rig/rig.py up --nodes 1
curl -XPUT localhost:19200/s -H 'content-type: application/json' \
  -d '{"settings":{"number_of_shards":1,"number_of_replicas":0}}'
cp target/stock-rig/run/stock-0/data/nodes/0/indices/<uuid>/0/_state/state-0.st java-state-0.st
python3 scripts/stock-rig/rig.py down
```

The lease file, on `rig.py up --nodes 2`:

```bash
curl -XPUT localhost:19200/leasefx -H 'content-type: application/json' \
  -d '{"settings":{"number_of_shards":1,"number_of_replicas":1}}'
sleep 35   # past the 30 s lease background sync
cp target/stock-rig/run/stock-0/data/nodes/0/indices/<uuid>/0/_state/retention-leases-*.st java-retention-leases-1.st
```

The recorded files change only when a new recording replaces them; never edit them by hand.
