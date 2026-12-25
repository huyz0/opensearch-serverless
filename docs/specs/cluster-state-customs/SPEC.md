# Stock cluster-state customs

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) milestone 1 (a Rust node joins a stock cluster): slice B of the parallel plan. Every cluster state a stock 3.10.0 cluster manager sends carries customs, the named values core features and plugins add to `Metadata` and `ClusterState`. Java writes a custom as its name and its fields with no length, so a node that cannot decode one cannot read the rest of the state: each custom must be decoded, or the state refused by its name.

## Change

`crates/stock-cluster-state/src/customs/` fills the `CustomRegistry` that slice A's codec reads customs through:

- A codec per custom, full and diff form, with apply: `index-graveyard`, `repositories`, `ingest`, `search_pipeline`, `stored_scripts`, `weighted_shard_routing`, `decommissionedAttribute`, `view`, `deployment`, `queryGroups` (metadata); `repository_cleanup`, `snapshot_deletions`, `restore` (cluster state). Second PR: `snapshots` (cluster state) and `persistent_tasks` (metadata), whose tasks carry named params and states: the ones a 3.10.0 bundle registers are cross-cluster replication's index, shard and auto-follow tasks, all decoded; any other name refuses the state with `StateError::Unsupported` naming it. Third PR: `component_template`, `index_template` (composable templates, with context and data stream template) and `data_stream` (metadata), reusing the codec's alias, mapping and settings types. Fourth PR: cross-cluster replication's `replication_metadata` (a map whose entries are never diffed: a changed follower is an upsert, and an entry diff is refused as Java's `readDiff` throws) and `bulk_replication_task` (whose diff is the whole value after, with no flag). Fifth PR: the security plugin's `security` (cluster state) and k-NN's `opensearch-knn-blocked-models` (metadata, with its own added/removed diff), ported from the 3.10.0.0 plugin jars' bytecode since their source is not in these trees; both are Java sets, compared without order and written back in wire order.
- `REFUSED`: every other custom name a 3.10.0 node with all its bundled plugins registers, each with the reason it is not decoded. A state carrying one is refused with its name (`StateError::UnknownCustom`), and `refusal_reason` gives the reason for the message the join refusal is reported with. After the fifth PR it is empty: every custom a 3.10.0 bundle writes is decoded. It stays for a later version's or plugin's custom that is not ported yet.
- Fixtures under `fixtures/stock-3.10.0/customs/`: each custom's bytes and diffs as a stock 3.10.0 node with every bundled plugin wrote them, and that node's named-writeable registry names. Customs a one-node cluster cannot create from REST are written by the 3.10.0 classes themselves (`tools/fixture/Synth.java`).

Nothing outside the crate changes. No serverless code, request or response changes.

## Acceptance criteria

- AC-1: Every recorded full custom of a decoded name decodes with no bytes left and writes back byte for byte.
- AC-2: Every recorded diff of a decoded name decodes, writes back byte for byte, and applied to the custom before it equals the recorded custom after it.
- AC-3: Every `Metadata.Custom` and `ClusterState.Custom` name in the recorded 3.10.0 registry (all bundled plugins installed) is either decoded or in `REFUSED` with a reason, never both; nothing is decoded or refused that the registry lacks; every decoded name has recorded bytes.
- AC-4: A refused or unknown custom is refused with `StateError::UnknownCustom` carrying its scope and name; `refusal_reason` gives a refused name's reason and none for a decoded one.
- AC-5: Malformed and truncated customs are errors, never panics: every prefix of each recorded custom and diff, and the first recorded customs and diffs with bytes flipped, are read without panicking, and no strict prefix reads as the whole value.
- AC-8: Decoded fields are the values the node was given (names, generations, times, states, reasons), so two fields of one type read in swapped order fail.
- AC-10: A composable template's context and named timestamp field, which a one-node REST scenario cannot create, round-trip and no prefix of one reads; a template alias named twice, and a flagged null `_meta`, are refused.
- AC-11: An entry diff in `replication_metadata` is refused; a `bulk_replication_task` diff applies as the value after and only to that custom.
- AC-12: A security instant Java would refuse or normalise, a config type outside the nine 3.10.0 registers, or a config or blocked model id listed twice, is refused; a blocked-models diff applies as Java's (added, then those before not removed) and refuses removing more ids than there are.
- AC-9: Every `PersistentTaskParams` and `PersistentTaskState` name in the recorded registry is decoded; task params or a state of another name is refused with its name; a task state its task cannot be in is refused; tasks nested past `MAX_TASK_DEPTH` are refused, never recursed into.
- AC-6: A graveyard diff removing more tombstones than there are, or applied to another custom, is refused.
- AC-7: `port-map.tsv` has a row for every source file under `src/customs/` naming its 3.10.0 Java source.

## Test plan

- AC-8: `src/customs/value_tests.rs`.
- AC-1, AC-2, AC-3, AC-5: `src/customs/fixture_tests.rs` over `fixtures/stock-3.10.0/customs/`. A field read in the wrong order, a lost tag or an order-sensitive comparison fails the byte or equality check.
- AC-4: unit tests in `src/customs/mod.rs`.
- AC-6: unit tests in `src/customs/graveyard.rs`.
- AC-10: unit tests in `src/customs/templates.rs`.
- AC-11: unit tests in `src/customs/replication.rs`.
- AC-12: unit tests in `src/customs/plugins.rs`.
- AC-9: `src/customs/fixture_tests.rs` (the registry names) and unit tests in `src/customs/replication_tasks.rs`.
- AC-7: `scripts/check-port-map.py`.

## S3 request budget

Unchanged: the crate makes no request and nothing calls it yet.

## Switch

None needed: the crate is built only under oss-node's `stock` Cargo feature (off by default) once a node depends on it.

## Risks

- A field Java writes only in states not recorded (a repository's crypto settings, a failed shard restore) could be read wrong; each is ported from the 3.10.0 source and the round trip on more recorded bytes would reveal it.
- `weighted_shard_routing` is read whole: Java reads it only when bytes remain, which inside a state is always, and always writes it.
