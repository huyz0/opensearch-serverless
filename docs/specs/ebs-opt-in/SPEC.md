# EBS-only as a per-index opt-in

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md). Huy (2026-12-08), after the comparison with stock OpenSearch:
- EBS-only is an opt-in storage mode per index;
- the hybrid mode (the object store durable, local copies warm) stays the default at scale;
- the copy gate observes by default and enforces per index;
- cold tenants get fewer warm copies;
- measure before changing any default: write p99 with and without the quorum log, refresh lag under enforce, and re-copy time after losing an AZ.

## Where things stand

Every knob below is a persisted setting ([ebs-settings](../ebs-settings/SPEC.md)).
- `serverless.copies.publish_gate` (`off`, `observe` or `enforce`) is cluster-wide. Its default is `off`. A writer that starts with it `off` has no gates until it restarts (`boot/config/copy_gate.rs`, `boot/follow.rs`).
- `index.serverless.copies.min` (1 to 8) overrides the cluster's `serverless.copies.min` (2). It is capped by `serverless.copies.max`.
- Zones come from stock's forced awareness values, or else from `serverless.copies.min_zones`.
- In the hybrid mode the object store counts as one copy, in a zone of its own (`WriterCopy::Regional`).
- In the hybrid mode a holder fills its copies from the object store: GETs, which are the bill. It reads from a same-zone peer first only when `serverless.copies.peer_reads` is `copies` ([ebs-peer-reads](../ebs-peer-reads/SPEC.md)).
- Not built: the quorum write log (ADR 0900 slice 5), the `state` role (slice 4), EBS-only repair, and disk weights.

A writer cannot keep an index's acknowledged writes off the object store until the quorum log exists. Today every write log and commit is in the object store.

## Options for review

- **O1, the switch.**
  - (a) A new final index setting, `index.serverless.storage.mode`: `hybrid` (default) or `ebs`. It is set at create or through a restore's `index_settings`, and a `PUT _settings` naming it is 400.
  - (b) Reuse stock `index.remote_store.enabled`, with `true` (our default) meaning hybrid and `false` meaning EBS-only. Stock defaults it to `false` and sets it from node attributes in 2.x and 3.x.
  - (c) `index.serverless.durability`: `object_store` or `copies`, naming what keeps acknowledged writes.
- **O2, mutability.**
  - (a) Final: changing the mode needs a reindex or a restore.
  - (b) Dynamic, with a migration in each direction: EBS to hybrid uploads; hybrid to EBS waits for copies and the quorum log.
- **O3, `ebs` before it is real.** The quorum log and EBS-only repair are not built.
  - (a) Refuse `ebs` at create and restore until both exist, with a message naming what is missing. Either 400 or 501.
  - (b) Accept `ebs` only behind a static experimental cluster switch, and until then treat it as hybrid plus enforce.
  - (c) Add only the key now, with `hybrid` as its one accepted value.
- **O4, the gate mode for one index.**
  - (a) A new dynamic `index.serverless.copies.publish_gate` (`off`, `observe` or `enforce`) overriding the cluster setting. An `ebs` index always enforces, and any other value on it is refused.
  - (b) No per-index gate knob: `ebs` means enforce, and hybrid follows the cluster setting.
  - (c) A boolean `index.serverless.copies.enforce`.
- **O5, the installed gate.** Today a writer has gates only if the cluster setting was on at start.
  - (a) Install gates on any writer whose node has local copies, or whose cluster setting is on, so an index-level value works without a restart. An index that resolves to `off` publishes as today.
  - (b) Keep "restart to turn on": an index-level value works only on writers started with the cluster gate on.
- **O6, the cluster default.**
  - (a) `serverless.copies.publish_gate` stays `off` until AC-7 is measured. In hybrid, observe makes holders fill copies from the object store: GETs for every active shard on every publish.
  - (b) Change it to `observe` now, as the direction says.
- **O7, fewer copies for cold tenants.**
  - (a) Nothing new: `index.serverless.copies.min: 1` already means the writer's copy alone (in hybrid, the object store), so the gate asks no holder.
  - (b) A cluster default chosen by tier.
- **O8, buckets.** `ebs` is refused for an index created into a shared tenant bucket, the same as the copy-confirm holder (3a).
- **O9, a mixed fleet.** The Java shell cannot serve an `ebs` index and ignores unknown index settings. The slice that lifts O3 also needs a check that every node is Rust.
- **O10, reading the mode.** `IndexInfo` carries `storage_mode` beside `min_copies`, parsed in `descriptor_routes`. `create_settings` adds the keys to its READ list. `include_defaults` shows the default.

## Decisions

Two independent reviews (A and B) agreed on every group except O5, which a tie-break (C) settled. Each reviewer read the options and the code, not a proposal.

- **O1: (a) `index.serverless.storage.mode`, `hybrid` or `ebs`.**
  - Stock `index.remote_store.enabled` defaults to `false`. Templates, `include_defaults` copies and stock snapshot metadata would carry that `false` and silently select the less safe mode. Today it is refused 501 at create, and it stays refused.
  - (c) names how the mode works, not the choice, and would have to grow when the `state` role lands.
- **O2: (a) final.** A migration in either direction is a large background job that nobody has specified or measured. A dynamic mode comes later, as its own spec.
- **O3: (a) together with (c), answered 501.**
  - The key, its parse and the refusal land now, with `hybrid` as the only accepted value.
  - `ebs` answers 501 `unsupported_index_option`, the status `create_settings::refuse_others` already uses for "not yet". The message names the quorum log and EBS-only repair.
  - (b) was rejected by both reviews: a mode that reads `ebs` but behaves as hybrid misreports durability, and its persisted descriptors would change meaning later.
- **O4: (a) as an override.**
  - Unset follows the cluster setting. `include_defaults` shows the registered default (`off`), as `index.serverless.copies.min` shows its registered 2. The resolved value would need the cluster register on a read path; this was changed while building slice a.
  - `ebs` always resolves to enforce, and any other value on an `ebs` index is refused.
  - The mode is read from the index cache the writer already uses for `copies.min` (`routes.cached`). That costs no request, and nothing is read from a register per index.
  - For an `ebs` index, an unknown mode (a cache miss, or `OSS_INDEX_CONFIRM_MS 0`) resolves to enforce. It never falls back to the cluster's `off`.
- **O5: tie-break variant, "install always, decide per publish".**
  - A wanted (b): `gated` changes the writer's scheduling even when every index is off.
  - B wanted (a): a gate set to `off` makes no requests.
  - C read the code and found both right. The gate itself is free under off. `gated` (`writer/publishing.rs`) is not: it raises flush threads from 1, raises pass threads to at least 8, filters for due shards first, swaps the node-wide `Wide` publish lock for per-shard locks, and blocks publishes until `set_copy_gates`.
  - Decision:
    - `CopyGates` is built on every writer (no early return in `wire_copy_gates`), and the "restart to gate" warning goes.
    - Each publish resolves its key's mode with no request. A key that resolves off takes the `Wide` lock, skips the install wait and is not gated: exactly today's path.
    - A pass uses gated thread counts only when some candidate resolves on.
    - First, `Wide` and per-shard locks must exclude each other. `wide` becomes a reader/writer lock: off publishes take the write side, gated ones take the read side plus the busy set.
- **O6: (a) keep `off`.** In hybrid, observe adds holder GETs for every active shard on every publish. It becomes the default only after AC-7.
- **O7: (a), with a floor for `ebs`.** `copies.min: 1` already serves cold hybrid tenants. Once `ebs` is accepted, `copies.min` below 2 is refused on an `ebs` index, at create and on a `PUT`. No tier is persisted anywhere for (b) to read.
- **O8: agreed and extended.** `ebs` is refused for an index created into, restored into or automatically placed in a shared tenant bucket, templates included.
- **O9: stronger than a create-time check (both reviews).** A Java node, or a rolled-back Rust binary, ignores the unknown key and would serve an `ebs` index from an object store that does not hold its data. The slice that lifts O3 must do two things:
  - make an `ebs` descriptor fail closed for older readers, with a format marker they refuse;
  - check that every node is Rust from the leases already read, at create, at restore and at every writer open.
  
  It must also check that a Java descriptor rewrite cannot drop the key, and check the Java lease size cap.
- **O10: agreed.** `IndexInfo.storage_mode` is an enum, not a string. A missing key means `hybrid`, so existing indices need no rewrite on upgrade. Counting the object store as the writer's copy (`object_store_keeps_commits`, `WriterCopy::Regional`) must read the index's mode, not a node-wide `true`, once `ebs` is accepted.
- **Risks recorded for the slices that accept `ebs`:**
  - snapshots of an `ebs` index;
  - lowering `min_zones` or `copies.max` under a live `ebs` index (`Shape` cuts the count);
  - delete and tombstone records with no object-store copy;
  - cross-AZ bytes billed both ways for the quorum log, to be measured beside AC-7.
  - a holder past the high disk mark sheds idle shards without copying them first (docs/specs/ebs-disk-shed). Shards of an `ebs` index need the copy-first walk instead (skipped by the shed since docs/specs/ebs-accept EA-vi-d1; the copy-first shed is EA-vi-d2), and the drain's final reconcile must reconcile against `held_shards()`.

## Acceptance criteria

- AC-1: A create with `index.serverless.storage.mode: hybrid` succeeds and reads it back. `include_defaults` shows `hybrid` for an index that never set it. An unknown value is 400.
- AC-2: A create, or a restore through `index_settings`, with `index.serverless.storage.mode: ebs` is 501 `unsupported_index_option`, and the message names the quorum log and EBS-only repair. `index.remote_store.enabled` stays 501.
- AC-3: A `PUT _settings` naming `index.serverless.storage.mode` on an existing index is refused, as other create-only keys are (501), and the index is unchanged.
- AC-4: `index.serverless.copies.publish_gate` accepts `off`, `observe` and `enforce`, is dynamic, and any other value is 400. `include_defaults` shows the registered default, as `index.serverless.copies.min` does.
- AC-5: With every index resolving off, a writer with gates installed uses one flush thread, one pass thread (packs off) and the `Wide` lock, and sends no confirm request. These match today's numbers.
- AC-6: On a writer started with the cluster gate `off`, an index set to `enforce` is gated on its next publish, without a restart: a booted test sees the publish wait for a holder. A sibling index with no setting publishes without asking. Setting the index back to `off` restores one-thread flushes.
- AC-7: With the cluster gate `enforce`, an index set to `off` publishes without asking holders.
- AC-8: An off publish and a gated publish of the same shard never overlap, a unit test with a planted gate. A publish of an off key before the gates are installed succeeds.
- AC-9: Measured on the emulator (provisional), recorded in VERIFIED with the commands:
  - publish-to-visible lag, 50th and 99th percentile, under off, observe and enforce, with 3 nodes and 2 copies;
  - object-store GETs per publish in hybrid under observe, with peer reads off and on;
  - re-copy time for 1 GiB of held extents after one of two zones stops.
  
  Write p99 with and without the quorum log is blocked on the quorum log.
- AC-10: The existing booted gate tests (`ebs_publish_after_copies_boot`, `ebs_drain_boot`, `ebs_copy_confirm_boot`) pass unchanged.

## Slice a as built

Reviews of the code (two, agreeing) found two bugs, both fixed and tested:
- A shard short under its index's enforce stayed shown after the index was set off. A round or readiness check under a mode that holds nothing back now clears it and its backoff.
- Removing the index's mode could not undo a learnt enforce. The index source now tells a miss (`None`, the last mode is kept) from an index cached with no mode (`Some(None)`, the cluster's mode is followed).

Also from the reviews:
- the storage-mode parse fails closed on any value present that is not the text `hybrid`;
- a restore whose captured settings name another storage mode is refused 501, whether or not `index_settings` is given.

Left as known:
- the stats section's `mode` shows the cluster's mode;
- a readiness check made before a shard's publisher exists uses a fresh gate, which knows no index mode on a cache miss. This matters once `ebs` is accepted, and that slice must make an unknown mode of an `ebs` index enforce.

## Slice b as built

- Gates are built on every writer (`boot/push_wiring.rs`), at mode off until the register's first read. A writer made to expect them (the cluster's gate on at start) still publishes nothing before they are installed.
- `Publishing::offer_copy_gates` installs them on any other writer. `CopyGates::resolves_on` gives each publish its key's mode with no request: the index's own, else the cluster's, which is also used on a cache miss.
- A key that resolves on takes its own publish lock. One that resolves off takes the node-wide lock and also its shard's own (`writer/gate.rs`), so the two never overlap.
- Pass and flush threads rise only while the cluster's mode is on, or some shard was last found on.
- The "restart to gate" warning is gone. Node stats show the gate's section only while gating may happen (`WriterRole::gating_copy_gates`): the cluster's mode is on, some shard was last found on, or some shard is short or was refused at open.
- From the two code reviews (both found the first):
  - On an index-cache miss, a key keeps what it was last found, as its gate keeps the mode it learnt (`CopyGates::resolves_on` answers `None`). Otherwise an enforcing shard could hold the node-wide lock through a confirm round.
  - The key is noted before packs or an expecting node pick the shard's own lock. With packs on, the default, it was never noted.
- Left as known:
  - A shard set back to off stays noted until it publishes again or is let go, so threads stay raised for it.
  - A writer started with the cluster's gate off uses the default copy rule and deadline until the register's next poll.
  - An off publish clones the cached index entry about three times (lock choice, readiness, confirm).

## What the measurements say

Measured on the emulator and provisional (VERIFIED AC-9).
- **Refresh time.** A gated publish adds about 10 ms at p50 and 13 to 27 ms at p99 on one machine.
- **GETs.** In the hybrid mode a gated publish makes about 4.4 times the GETs, about 21 more for each publish. That keeps the cluster's gate `off` by default (O6) and makes `observe` a per-index choice, not a default.
- **Lowering the GET cost.** Two follow-ups would bring it down:
  - holders copying from a same-zone peer that already holds the files, not from the object store;
  - holders copying packed extents in fewer, larger reads.

  Both need a design of their own.
- **Re-copy after losing a holder.** It runs at the copy pace, about 126 MiB/s here. A shard holding 1.8 GiB needs about 15 s, which is longer than the default 10 s confirm timeout, so its publish is refused and retried until the copy lands. EBS-only repair should copy before the next publish needs it, and the timeout should scale with the bytes to copy.

## Out of scope

- The quorum log, the `state` role, EBS-only repair, and changing an existing index's mode (a reindex or a restore with `index_settings` does that).
