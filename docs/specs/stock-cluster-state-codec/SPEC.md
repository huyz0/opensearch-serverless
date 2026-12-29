# Stock cluster state codec

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) phase 1 (stock member): slice A of the parallel plan. A Rust node in a stock cluster must decode the `ClusterState` the Java cluster manager sends on join (`ValidateJoinRequest`) and publishes after, in full and diff form, at the cluster's wire version, 3.10.0 first.

## Change

A new layer-2 crate, `oss-stock-cluster-state` (`crates/stock-cluster-state`), sans-IO, depending only on `oss-transport` for the stream encodings:

- The model: `ClusterState`, `Metadata` (persistent and transient settings, hashes of consistent settings, `IndexMetadata` with settings, mappings, aliases, custom data, in-sync allocation ids, rollover infos, context, ingestion status, split shards, primary terms; legacy templates; `CoordinationMetadata` with terms, voting configurations and exclusions), `RoutingTable` (`IndexRoutingTable`, `ShardRouting`, `UnassignedInfo`, `RecoverySource`, `AllocationId`), `DiscoveryNodes`, `ClusterBlocks`.
- Their readers and writers at wire version 3.10.0, full and diff (`ClusterStateDiff`, `MetadataDiff`, `IndexMetadataDiff`, `RoutingTableDiff`, complete diffs, map diffs), and applying a diff.
- Customs (`Metadata.Custom`, `ClusterState.Custom`) are decoded through `CustomRegistry`. This slice ships the trait, the registry and a stub that decodes none; the customs slice fills `src/customs/`. An unknown custom refuses the state with its name: Java writes customs without a length, so one cannot be skipped.
- Only wire version 3.10.0 is spoken; any other is refused (`WireCtx::new`).

Nothing depends on the crate yet. `oss-node` will depend on it under the Cargo feature `stock` (off by default), wired by the stock-mode thread, not here. No serverless code, request or response changes.

The first PR lands the crate skeleton (errors, wire context, stream helpers, generic values, settings, map and diff machinery, the custom trait and registry, the stub) so the customs slice can start; the model and its codec follow.

## Acceptance criteria

- AC-1: `GenericValue`, `Settings`, `CompleteDiff` and `MapDiff` round-trip every variant byte for byte and match hand-written Java bytes; hash maps and sets compare without order; generic tags a registry resolves (28) and values nested past `MAX_DEPTH` are refused.
- AC-2: A registry without a codec for a custom refuses it with `StateError::UnknownCustom` naming its scope and name; the stub registry decodes none; a second codec for a name is refused; a codec returning a custom of another name is refused; a custom round-trips by name and through a complete diff.
- AC-8: Readers reserve at most `PREALLOC_CAP` items before reading them, so nested counts cannot multiply the memory an input asks for; the in-sync ids diff key is read as the 4-byte int Java writes (`VIntKeySerializer.INSTANCE` is an `IntKeySerializer` at 3.10.0).
- AC-3: `WireCtx::new` refuses every wire version but 3.10.0.
- AC-4: Recorded 3.10.0 full states (at least: an empty cluster, two indices with replicas, the same after a mapping update) decode, and re-encode byte-identical.
- AC-5: Recorded 3.10.0 diffs between consecutive recorded states decode, re-encode byte-identical, and applied to state N give a state equal to the recorded state N+1.
- AC-6: Malformed and truncated input is an error, never a panic: every prefix of each fixture, and each fixture with each byte flipped, is read without panicking.
- AC-9: Each index's metadata and routing sit behind an `Arc`, so a state built from another shares the indices it leaves alone: a recorded diff applied to state N gives the very same index metadata (pointer-equal) for every index it neither diffs nor upserts, and the same index routing for every index it does not replace, so a follower's apply and a leader's next state share each unchanged index's value rather than copying it (the map of names is still copied). `Map::insert_shared` and `Map::make_mut` insert a new shared value and change one in place, copying it first when shared.
- AC-10: A diff is made from two states (`ClusterStateDiff::between`, as `ClusterState.diff` on a cluster manager): over every recorded pair of consecutive states it writes the bytes Java wrote, except that Java sends unchanged cluster blocks whole when it rebuilt them (it compares `ClusterBlocks` by identity), and it applies to the state before to give the state after; every recorded custom diff is made again from its two customs and applies, byte for byte Java's except two customs whose diff lists entries in a Java hash order (k-NN blocked models, replication metadata); the graveyard's diff follows `IndexGraveyardDiff` in every shape; a custom the registry cannot read refuses the diff.
- AC-7: `port-map.tsv` has a row for every source file naming its 3.10.0 Java source.

## Test plan

- AC-1 to AC-3: unit tests in each module (`wire`, `diff`, `custom`, `customs`, `ctx`); each would fail on a tag written as another, a map diff applied out of Java's order, or a lookup that falls back silently.
- AC-4, AC-5: `tests/fixtures.rs` over bytes recorded from a stock 3.10.0 node (Java `ClusterState.writeTo` for full states, `ClusterState.diff(...).writeTo` for diffs), stored under `tests/fixtures/` with the recorder plugin beside them. A field read in the wrong order or a tag lost fails the byte comparison. The test registry decodes the customs those states carry (an empty cluster already holds the index graveyard) with a test-only codec, until the customs slice lands.
- AC-9: `a_diff_shares_the_indices_it_leaves_alone` in `tests/fixtures.rs`.
- AC-10: `a_diff_made_from_two_states_is_the_one_java_wrote` in `tests/fixtures.rs`; `every_recorded_custom_round_trips_and_its_diffs_apply` in `src/customs/fixture_tests.rs`; `a_made_diff_is_the_javas_for_every_shape` (graveyard), `a_whole_custom_diffs_as_the_custom_after`, `a_made_diff_carries_each_part_in_its_own_form_and_applies`, `a_state_diff_with_a_custom_no_codec_reads_is_refused`.
- AC-6: `tests/fuzz.rs`, every prefix and every single-byte flip of each fixture.
- AC-7: `scripts/check-port-map.py`.

## S3 request budget

Unchanged: the crate makes no request and nothing calls it yet.

## Switch

None needed: built only under the `stock` Cargo feature (off by default) once a node depends on it; a serverless build does not compile it.

## Risks

- A field Java writes only in states this slice did not record (a snapshot recovery source, a failure in `UnassignedInfo`) could be read wrong; the byte round trip on more recorded states reveals it. An unassigned failure is kept as its raw bytes and written back as read, but only when `oss-transport`'s exception reader can find where it ends. It reads the 3.10.0 exception types with no fields of their own and those with fields that shard, recovery and transport failures raise (shard state, connect and send failures, recovery phases); a failure whose chain holds a type it still does not know (a search phase failure, a cluster block, a script error) is refused with the whole state.
- A later 3.x changes a field's encoding: the version check refuses it until its fixtures are recorded.
