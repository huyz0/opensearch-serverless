# Stock OpenSearch 3.10.0 transport recordings

Frames a real stock 3.10.0 cluster sent between its nodes, recorded by [scripts/stock-rig](../../scripts/stock-rig/README.md) and read with `oss_testkit::stock_fixtures`. Nothing here is written by hand.

| Recording | Made by | Holds |
|---|---|---|
| `three-nodes` | `rig.py record --out fixtures/stock-3.10.0/three-nodes` (min distribution, 3 nodes) | cluster formation (pre-vote, start join, join, validate join), 33 publications with their commits (full states and diffs: two index creations, a mapping update, a dynamic mapping update, a persistent setting, a deletion), leader and follower checks, peer recovery, shard bulk on primary and replica, global checkpoint sync, mget, search query phase, refresh and flush broadcasts, node and index stats |
