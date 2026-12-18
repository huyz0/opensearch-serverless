# Metadata on the state store

## Serves

ADR 0908 (on `feature/ebs-mode`, [link](https://github.com/huyz0/opensearch-serverless/blob/feature/ebs-mode/docs/adr/0908-ebs-metadata-and-membership-without-the-object-store.md)), slice G1: the metadata callers go through the `StateStore` seam ([state-store](../state-store/SPEC.md)), so an EBS cluster can later keep them on the `state` role. On the bucket, which stays the default and the only backend on main, nothing changes: the same requests in the same order.

## Change

- `StateStore::put` and `StateStore::remove`: the object-store shaped writes the catalog makes outside a register protocol (a tombstone marker found by listing, an unconditional delete of a name). Default methods create-or-swap and delete-from-the-generation-read, at most 8 attempts each, then `BlobError::Protocol`. `BlobState` overrides them with its store's own PUT and DELETE, so on the bucket each is still one request. `MeteredState` passes them on, counting a put as a swap and a remove as a delete.
- `DescriptorStore` keeps its object store (an index's data, the key rules a layout must meet) and reaches every register through a `state`: names, descriptors, aliases, tombstones, tombstone markers, the sweep's listing and claims, name listings. `with_state` sets it; `new` keeps the object store's own registers.
- `ChangeStripes` and `ClusterConfig` the same, with `with_state`. `ClusterConfig` still announces a change for its object store.

Not in this slice: leases and the members index (`oss-cluster`), shard heads and commit registers (writer, reader, node), the other admin families (templates, pipelines, security doc sets, PIT states, reclaim queue), which stay on the object store; the backend setting (G2a).

## Acceptance criteria

- AC-1: On `MemState`, `put` creates an absent register and replaces a present one, including one over 4 KiB, and `remove` deletes any generation and succeeds on none; a register that moves under every attempt ends in `BlobError::Protocol` after 8 reads, and a failed read is the caller's error.
- AC-2: On `BlobState` over the emulator, `put` is one PUT and `remove` one DELETE; through `MeteredState` over it, the same one PUT and one DELETE reach the bucket and the counts are one swap and one delete.
- AC-3: A catalog script (create, update, stale update, alias, refused create, resolve, list page, names, tombstone delete, sweep, re-create, unconditional delete, cluster setting) gives the same answers with its registers on `MemState` as on the bucket, and with them on `MemState` makes no request to the object store.
- AC-4: The same script makes exactly as many state operations on `MemState` as requests on the bucket.
- AC-5: Every existing exact request count of `oss-meta`'s descriptor suite (emulator, S3 client, filesystem) is unchanged.

## Test plan

- AC-1, AC-2: `crates/blob/tests/state_shaped.rs`.
- AC-3, AC-4: `crates/meta/tests/descriptors/catalog_on_state.rs`; seen red with `ChangeStripes::with_state` planted as a no-op (5 GETs and 5 PUTs reached the bucket).
- AC-5: `cargo test -p oss-meta`.

## S3 request budget

Unchanged: AC-2 and AC-5.

## Switch

None: on main nothing calls `with_state`, so the bucket is the only backend. G2a adds the node setting (`serverless.state.metadata.backend`, default `blob`) on `feature/ebs-mode`.

## Risks

- A store built with `new` and another with `with_state` in one deployment would split the catalog. Mitigation in G2a: one node setting picks the backend for every store, and a formation marker refuses a node on another.
- A marker written by `put` on the bucket is a plain object, on a register backend a register: only listed and removed, never read, so both work.
