# Stock OpenSearch 3.10.0 transport recordings

Frames a real stock 3.10.0 cluster sent between its nodes, recorded by [scripts/stock-rig](../../scripts/stock-rig/README.md) and read with `oss_testkit::stock_fixtures`. Nothing here is written by hand.

| Recording | Made by | Holds |
|---|---|---|
| `three-nodes` | `scripts/stock-rig/rig.py record --out fixtures/stock-3.10.0/three-nodes` (min distribution, 3 nodes) | 477 frames of 40 actions: cluster formation (pre-vote, start join, join, validate join), 40 publications with their commits (full states and diffs: two index creations, a mapping update, a dynamic mapping update, a persistent setting, a deletion), leader and follower checks, peer recovery, shard bulk on primary and replica, global checkpoint sync, get, mget, can-match, query and fetch phases, refresh and flush broadcasts, node and index stats |

Reading them:

- No frame is compressed at the transport level: 3.10.0 does not compress by default (`transport.compress`). `publish_state` and `join/validate_compressed` still carry a deflated cluster state **inside** their message, which the frame's `compressed` column does not show.
- `to_node` is the node a connection was opened to. The manifest does not name the sender; a request's sender is the other end of its connection, which its `internal:transport/handshake` answer identifies.
- `rest/<nn>-<name>.json` numbers follow the scenario's steps, state and health steps included, so they skip.
- Re-recording replaces every UUID, so a test pins what a frame says, not its bytes in another recording.
