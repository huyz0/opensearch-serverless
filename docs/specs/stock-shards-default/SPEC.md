# Stock shards on a Rust node: on by default

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), M4 acceptance: a Rust member that joins a stock cluster as a data node holds stock shards without being told to. Decision G of the M4 plan kept `serverless.node.stock_shards` off until the gaps were closed (gateway answers after a restart, failure reports, upkeep, replica-phase retries, retention leases, rebalancing) and a soak with mixed Java and Rust copies, restarts and node kills passed. The meaning of "on by default" was decided by two independent reviews, recorded in `/mnt/project-files/stock-mode/m4-default-on-options.md`.

## Change

- `crates/node/src/stock/placement/mod.rs`: `serverless.node.stock_shards` set `true` or `false` is as before. Unset, it is on for a member that serves no storage mode and names `serverless.node.local_copy_dir`, and off otherwise: a member serving hybrid or ebs, and a coordinating member naming no copy directory, are unchanged.
- A member whose setting resolves off while `<local_copy_dir>/stock` still holds a copy (a non-empty `<index uuid>/<shard>` directory) does not start, set `false` included: turning it off would strand those copies, the only one of a shard with no replica among them. This is a deliberate change for `false`, which used to start and leave the copies: deleting the directory once the copies have moved off is the explicit opt-in. The message says to set it true (unless the member serves a storage mode, which cannot hold them), or move the copies off and delete the directory; a directory that does not read refuses too. `<local_copy_dir>/stock` is built in one place (`placement::stock_root`).
- The member logs at start whether it holds stock shards and why (`stock shards on this member`, fields `on`, `why`).

## Acceptance criteria

- AC-1: Set true or false, the setting resolves as before; unset, it is on for a member naming a copy directory and serving no storage mode, and off for one serving a mode or naming no directory.
- AC-2: A member configured with a copy directory and nothing else holds stock shards under `<dir>/stock`.
- AC-3: A member off by its settings with a stock copy left under its copy directory does not start, and says why (set false, or serving ebs); no directory, an empty one or empty index directories do not count; a directory that does not read refuses.
- AC-4: On the stock rig, a member started with `serverless.node.stock_shards` unset takes copies from the balancer under writes and gives them back (`rig_rebalance.py --unset`).
- AC-5: The soak (`docs/specs/stock-shards-rebalance/rig_soak.py`, 40 minutes, four indices mixing Java and Rust copies under writes, the member killed and stopped, Java nodes killed, primaries promoted both ways) ends with every copy alike and holding every acknowledged write.

## Docs

`docs/how-to/node-settings.md` "Holding stock shards on a member": the default, the refusal, the query share and the rolling-upgrade note. Decision G of the M4 plan (default false until M4 acceptance) is closed by this change; `docs/specs/stock-shards-on-rust/SPEC.md` points here.

## Test plan

AC-1: `crates/node/src/stock/placement/tests.rs`. AC-2, AC-3: `crates/node/src/stock/config_tests.rs`. AC-4: `rig_rebalance.py --unset` against `rig.py up --nodes 3`. AC-5: `rig_soak.py` against `rig.py up --nodes 3`.

## S3 request budget

Unchanged: stock copies are on the member's local disk; a member holding them makes no object-store request for them.

## Switch

`serverless.node.stock_shards` stays the switch: `false` turns it off on any member. Default on where it can be, per the project's switch rule: the slices before this one measured the copy paths on the rig against Java (`docs/specs/stock-m4-bench`), and the soak measured recovery after faults.

## Risks

- A member that serves no storage mode and named a copy directory it never used becomes a data node holding stock copies once upgraded; the start log says so.
- The balancer moves copies onto a member as soon as it joins; in a rolling upgrade of members this means recoveries onto each.
- A member holding stock shards gives a query-memory share to searching them (`stock_query_bytes`, the query percent of `serverless.node.memory_bytes`).
