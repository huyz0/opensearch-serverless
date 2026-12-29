# A settings change is timed to every node on a live multi-node cluster

Third slice of [meta-hint-relay](../meta-hint-relay/SPEC.md) and [meta-hint-repair](../meta-hint-repair/SPEC.md). Huy stressed reliability: the relay and the digest probe were arithmetic and models, so this runs real nodes on one store behind an S3 front end and times each node.

## Change

A test, no product code: `crates/node/tests/it/meta_live.rs` boots N nodes (`META_LIVE_NODES`, default 6) over the suite rig (the emulator with latency: `scripts/rustfs-scope.txt` keeps RustFS for S3-compat checks, not scale or timing), changes `serverless.search.refresh_visibility` through one node and times every node until it reads it.

## Acceptance criteria

- AC-1: with the hint relay on and every node's own poll an hour away, every node reads the change in under 5 s.
- AC-2: a node no peer can reach (its advertised address is dead, it never probes) still reads the change, within two of its own poll intervals plus 3 s.
- AC-3: with every hint lost (the change hook replaced by a no-op) and one node polling, the other nodes read the change from digest probes alone within 20 probe intervals.
- AC-4: the same run at 12 and 24 nodes reports each phase's time to all nodes, S3 requests and process CPU (provisional numbers, in VERIFIED).
