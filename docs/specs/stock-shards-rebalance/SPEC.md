# Stock shards on a Rust node: joining a cluster that rebalances

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), M4 acceptance: a member holding stock shards joins a stock cluster with Java's default `cluster.routing.rebalance.enable: all`. It used to refuse any cluster that rebalances, because it once held primaries only and could take no copy by peer recovery; replica recovery, recovery from it, promotion and relocation both ways have since been built, so the balancer may move copies on and off it as on a Java node. The decision is recorded in `/mnt/project-files/stock-mode/m4-default-on-options.md` (two reviews agreeing).

## Change

- `crates/node/src/stock/placement/mod.rs`: `check_join` no longer asks a member holding stock shards for `cluster.routing.rebalance.enable: none`.
- `crates/node/src/stock/nodes.rs`, `host.rs`, `mod.rs`: a member holding stock shards reports the volume of its stock copies' directory (`<local_copy_dir>/stock`) as its one data path in its node stats, where it reported its working directory, so Java's disk threshold decider sees the disk the copies fill. The directory is made at start, so the disk is reported before the first copy lands.
- `crates/node/src/stock/shard_actions/stats.rs`: a stock copy's index statistics name that same directory as its data and state path, where they named none: Java's cluster info keys a copy's reserved space and its relocation accounting by that path, so the decider counts copies moving onto the member against its disk.

## Acceptance criteria

- AC-1: A member holding stock shards joins a cluster that rebalances, its other join checks kept.
- AC-2: A member holding stock shards reports its copies' directory as its data path, with that volume's sizes, and a stock copy's statistics name the same path.
- AC-3: On the stock rig, with rebalancing on, the balancer moves copies of indices with and without a replica onto the member under writes, and every copy off it once the member is excluded; each index ends green, its copies in sync, alike and holding every acknowledged id; the member reports its copies' directory as its data path (`rig_rebalance.py`).

## Test plan

AC-1: `crates/node/src/stock/placement/tests.rs`. AC-2: `crates/node/src/stock/nodes_tests.rs`, `crates/node/src/stock/shard_actions/stats_tests.rs`. AC-3: `rig_rebalance.py` against `rig.py up --nodes 3`.

## S3 request budget

Unchanged: stock copies are on the member's local disk.

## Switch

Behind `serverless.node.stock_shards`, as every stock copy. The check removed was a guard for a gap now closed; no switch of its own.

## Risks

- The balancer moves copies onto a member as soon as it joins; a large index moves by a file-based recovery at the cluster's recovery rate.
