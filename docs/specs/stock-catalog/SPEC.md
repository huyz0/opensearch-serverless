# Stock catalog: serverless indices in a stock cluster's state

## Serves

Milestone M2 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) (slice M2-B): the per-index view the serverless engines need for a `hybrid` or `ebs` index that lives in a stock cluster, read from the applied stock `ClusterState` ("Catalog", "Marker", "Other index settings", "Cost").

## Change

`crates/node/src/stock/catalog/`, built only with the `stock` feature, reached from `crates/node/src/stock/mod.rs` by its `mod` line:

- **Marker** (`marker.rs`): `index.routing.allocation.require.oss_storage_hybrid: true` or `..._ebs: true` maps to the storage mode and its `EngineCaps`. This file is the only stock file `scripts/check-mode-branches.py` lets name the storage mode (ADR 0218: "the stock `Catalog` alone maps the marker back to the storage mode"). A marker key naming no mode, a marker not `true`, or both markers are refused naming the key.
- **The guard**: an index this node holds as serverless whose marker is removed is refused by name and keeps its mode (never "now stock"); a marker that names the other mode likewise. A deleted index is dropped; a new index by the same name (another UUID) starts fresh.
- **View** (`view.rs`): name, UUID (`index.uuid`), storage mode, metadata/mapping/settings versions, open or closed, shard count, `number_of_replicas`, `auto_expand_replicas`, primary terms and in-sync allocation ids by shard, and the mapping: the `_doc` `CompressedXContent` inflated (stock's `DFL\0` + raw deflate, bounded by the reader's `MAX_MAPPING_BYTES`) and parsed by the reader's `Mapping`, with its JSON kept for the writer. A view that cannot be built is refused naming the index and the field; the index keeps its previous view.
- **Composite index settings** (`settings.rs`): stock keys from the applied state, `index.serverless.*` keys from the index's bucket record `stock-index-settings/<uuid>` under the cluster's base path (one JSON object of strings, at most 64 KiB), the storage mode shown from the marker when the record does not hold it. A record naming another mode than the marker is refused.
- **Create support for M2-E**: `create_settings` splits a create's settings: `index.serverless.storage.mode` becomes the marker, every `index.serverless.*` key moves to the record; an unknown mode, a serverless key without a mode, or a hand-set marker are refused naming the setting. `Catalog::keep_create_settings(uuid, ..)` writes the record of the index the manager created and reads it into the view; `Catalog::refresh(uuid)` reads a record again.
- **Concurrency**: `Catalog::apply` runs on the follower's thread; readers take `Catalog::views()`, an `Arc` snapshot, from any thread. `apply` and `refresh` hold one lock, so a refresh never races an apply.

Not changed: the serverless catalog and every file outside `crates/node/src/stock/catalog/`, except the `mod catalog;` line in `crates/node/src/stock/mod.rs` and the allow-list entry for `marker.rs` in `scripts/check-mode-branches.py`. Calling `apply` on each committed state is the stock-mode thread's integration (the applier and driver are its files); M2-C and M2-E call the views, `create_settings`, `keep_create_settings` and `refresh`.

## Acceptance criteria

- AC-1: every recorded 3.10.0 state (single-node 5 to 16, three-node 2 to 53) has no serverless index and the catalog reads no record for them.
- AC-2: a recorded state with the hybrid (or ebs) marker planted on `logs` maps to the expected view: UUID, mode and caps, 2 shards, 1 replica, primary terms and in-sync ids equal to the metadata's, the `msg` field in the reader's mapping, `index.serverless.storage.mode` read as the mode; each recorded state of the single-node set with the marker planted maps to a view of its own versions and mapping (the recorded mapping update shows).
- AC-3: a planted removed marker is refused naming the index and the marker key, and the index stays serverless in this and later states; a marker naming the other mode is refused and the mode kept; malformed markers (`false`, an unknown mode, both) are refused by name and read nothing.
- AC-4: over 1,000 publications each changing one of 50 serverless indices' settings, the bucket is read exactly once an index first seen and once a changed index (GETs counted by the emulator's meter); 1,000 more that change only a mapping, only a stock index, or no metadata make no request.
- AC-5: a create's settings split into the manager's (marker in place of the mode) and the record's; the refusals name the setting; a record kept by `keep_create_settings` is read into the view, and the composite settings answer stock keys from the state and serverless keys from the record.
- AC-6: a mapping not compressed by stock's deflate, or larger than the reader's bound once inflated, and a record that is not a settings object, too large, or keyed by a UUID that cannot name a key, are refused by name.
- AC-7: the serverless catalog is unchanged: no file outside the slice's directory is edited except the `mod` line and the check's allow-list entry (`git diff --stat origin/main`), and `scripts/check-mode-branches.py` passes with `marker.rs` the only stock file naming the mode.

## Test plan

`crates/node/src/stock/catalog/tests.rs` over the recorded fixtures of `oss-stock-cluster-state`, markers planted in decoded states (no recording carries one yet: the marker is a plain group setting, recorded verbatim by stock). Each test was seen red against a planted fault (see VERIFIED.md).

## S3 request budget

Applying a state whose metadata version did not move: 0. A serverless index first seen, or whose settings version moved: 1 GET (one record, at most 64 KiB). Mapping-only changes, stock indices, idle indices: 0. `keep_create_settings`: 1 PUT + 1 GET, once a create. `refresh`: 1 GET a call. No LIST.

## Switch

The `stock` Cargo feature (off by default); nothing changes for a serverless node.

## Risks

- A record written after the manager publishes the index (UUIDs are the manager's) is not seen by other Rust nodes until the index's settings version moves or a caller refreshes: decided in the PR's reviews (see the PR), and M2-C refreshes a `Missing` record when it opens a shard.
- A Rust node restarted after a marker was removed sees a stock index: the guard holds only across states it applied.
- Stock mappings with a type other than `_doc` are refused (3.x writes only `_doc`).
