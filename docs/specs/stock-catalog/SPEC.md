# Stock catalog: serverless indices in a stock cluster's state

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) (slice M2-B): the per-index view the serverless engines need for a `hybrid` or `ebs` index that lives in a stock cluster, read from the applied stock `ClusterState` ("Catalog", "Marker", "Other index settings", "Cost").

## Change

`crates/node/src/stock/catalog/`, built only with the `stock` feature, reached from `crates/node/src/stock/mod.rs` by its `mod` line:

- **Marker** (`marker.rs`): `index.routing.allocation.require.oss_storage_hybrid: true` or `..._ebs: true` maps to the storage mode and its `EngineCaps`. This file is the only stock file `scripts/check-mode-branches.py` lets name the storage mode (ADR 0218: "the stock `Catalog` alone maps the marker back to the storage mode"). A marker key naming no mode, a marker not `true`, or both markers are refused naming the key.
- **The guard**: an index this node holds as serverless whose marker is removed is refused by name and keeps its mode (never "now stock"); a marker that names the other mode likewise. A deleted index is dropped; a new index by the same name (another UUID) starts fresh.
- **View** (`view.rs`): name, UUID (`index.uuid`), storage mode, metadata/mapping/settings versions, open or closed, shard count, `number_of_replicas`, `auto_expand_replicas`, primary terms and in-sync allocation ids by shard, and the mapping: the `_doc` `CompressedXContent` inflated (stock's `DFL\0` + raw deflate, bounded by the reader's `MAX_MAPPING_BYTES`) and parsed by the reader's `Mapping`, with its JSON kept for the writer. A view that cannot be built is refused naming the index and the field; the index keeps its previous view.
- **Composite index settings** (`settings.rs`): stock keys from the applied state, `index.serverless.*` keys from the index's bucket record `stock-index-settings/<id>` under the cluster's base path (one JSON object of strings, at most 64 KiB), the storage mode shown from the marker when the record does not hold it. The record is immutable and named by the stock setting `index.routing.allocation.exclude.oss_settings_record: <id>`, an allocation filter on an attribute no node carries (ADR 0218 amendment of 2026-12-25). An index naming no record (created through a Java node) has its mode only. A record that is missing, unreadable or names another mode than the marker leaves the view built with `Record::Failed` and no serverless setting; it is not read again until the index names a new id or a caller calls `Catalog::refresh(uuid)` (one GET, made outside the catalog's lock).
- **Create and update support for M2-E**: `create_settings(requested, id)` splits a create's settings: `index.serverless.storage.mode` becomes the marker, the record setting names `id`, and every `index.serverless.*` key goes to the record, validated (duplicates, 64 KiB) before anything is sent; an unknown mode, a serverless key without a mode, or a hand-set marker or record setting are refused naming the setting. The creator calls `Catalog::write_record(id, ..)` before the create, so every node reads the record the moment it sees the index. A serverless settings update writes a new record under a new id, then sets the record setting.
- **Concurrency and removal**: `Catalog::apply` runs on the follower's thread; readers take `Catalog::views()`, an `Arc` snapshot, from any thread. The record reads of one state run together (at most 16 at a time). Removed indices are reported by (name, UUID), so a name deleted and created again in one state reports the old UUID removed. A refused marker keeps the mode but the view is rebuilt from the current metadata, so primary terms and in-sync ids follow the state.

Not changed: the serverless catalog and every file outside `crates/node/src/stock/catalog/`, except the `mod catalog;` line in `crates/node/src/stock/mod.rs`, the allow-list entry for `marker.rs` in `scripts/check-mode-branches.py`, the slice's `port-map.tsv` rows and one amendment line in ADR 0218. Calling `apply` on each committed state is the stock-mode thread's integration (the applier and driver are its files); M2-C reads the views and refuses to open a shard of an index with no view or a `Failed` record; M2-E calls `create_settings`, `write_record` and the views.

## Acceptance criteria

- AC-1: every recorded 3.10.0 state (single-node 5 to 16, three-node 2 to 53) has no serverless index and the catalog reads no record for them.
- AC-2: a recorded state with the hybrid (or ebs) marker planted on `logs` maps to the expected view: UUID, mode and caps, 2 shards, 1 replica, primary terms and in-sync ids equal to the metadata's, the `msg` field in the reader's mapping, `index.serverless.storage.mode` read as the mode, no record read; each recorded state of the single-node set with the marker planted maps to a view of its own versions and mapping (the recorded mapping update shows).
- AC-3: a planted removed marker is refused naming the index and the marker key, and the index stays serverless in this and later states while its primary terms follow the state; a marker naming the other mode is refused and the mode kept; malformed markers (`false`, an unknown mode, both) are refused by name and read nothing.
- AC-4: over 1,000 publications each naming a new record on one of 50 serverless indices, the bucket is read exactly once an index first seen and once a new record (GETs counted by the emulator's meter); 1,000 more that change only a mapping, only replicas (with the settings version moving), only a stock index, or no metadata make no request; a record missing from the bucket is read once and not again over later publications.
- AC-5: a create's settings split into the manager's (marker and record setting in place of the mode) and the record, validated before the create; the refusals name the setting; a record written before the create is read into the view at first sight, and the composite settings answer stock keys from the state and serverless keys from the record; a record that cannot be read leaves `Record::Failed` until a refresh reads it.
- AC-6: a mapping not compressed by stock's deflate, or larger than the reader's bound once inflated, and a record that is not a settings object, too large, or under an id that cannot name a key, are refused by name; a record naming another mode than the marker fails the view's record.
- AC-7: an index deleted and created again under its name, in one state or across states, is reported removed by its old UUID.
- AC-8: the serverless catalog is unchanged: no file outside the slice's directory is edited except those listed under Change (`git diff --stat origin/main`), and `scripts/check-mode-branches.py` passes with `marker.rs` the only stock file naming the mode.

## Test plan

`crates/node/src/stock/catalog/tests.rs` over the recorded fixtures of `oss-stock-cluster-state`, markers planted in decoded states (no recording carries one yet: the marker is a plain group setting, recorded verbatim by stock). Each test was seen red against a planted fault (see VERIFIED.md).

## S3 request budget

Applying a state whose metadata version did not move: 0. A serverless index naming a record id this node has not read (first seen, or a new record): 1 GET (at most 64 KiB), the GETs of one state in one round. Mapping, replica and other stock settings changes, stock indices, indices naming no record, idle indices: 0. A node starting or rejoining reads one record per serverless index that names one. `write_record`: 1 PUT, once a create or serverless settings update. `refresh`: 1 GET a call. No LIST.

## Switch

The `stock` Cargo feature (off by default); nothing changes for a serverless node.

## Risks

- Decided by two reviews (2026-12-25, both independently): records keyed by a writer-chosen id named in a no-op stock setting, not by the index UUID (the manager assigns it after other nodes may have applied the index); reads triggered by a new id, not by the settings version, which auto-expand moves on every Rust node join or leave.
- Records are never deleted with their index, and a failed create orphans one: a sweep is owed (one small object each).
- The record setting can be rewritten by a user like the marker; a changed id reads the new record, a removed one leaves the index with its mode only (not guarded).
- Marker values stock's filter decider also matches (`t*`, `true,x`, a list) are refused here, though Java places the shards on Rust nodes: M2-C must fail such a shard by name rather than open it.
- A Rust node restarted after a marker was removed sees a stock index: the guard holds only across states it applied.
- Dynamic mappings: the catalog's mapping is the applied state's, re-parsed when the mapping version moves (no request). A field the serverless writer maps dynamically reaches it, and `GET _mapping` through a Java node, only if the writer puts it through the manager first, as a Java primary does (`MappingUpdatedAction`, `indices:admin/mapping/auto_put`, acknowledged before the bulk is). That is the shard-actions writer's job (M2-D, with M2-C), not the catalog's; until it is done, readers on other nodes use the older mapping.
- Stock mappings with a type other than `_doc` are refused (3.x writes only `_doc`).
