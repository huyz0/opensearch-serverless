# Node packs on by default

## Serves

Parity plan R11.1 exit, [ADR 0024](../../adr/0024-node-packs-in-the-writer.md) (the flip is its own PR), [ADR 0025](../../adr/0025-node-pack-collection.md) (the collector that makes a default safe), the S3 cost rule. Flips the default set by [node-pack-wiring](../node-pack-wiring/SPEC.md).

## Change

`serverless.segments.node_pack.enabled` (`OSS_NODE_PACKS`) defaults to `true`, and `OSS_NODE_PACK_COLLECT` to `true` with it: a node that packs also collects, so a pack is never written that nothing deletes. `OSS_NODE_PACKS=false` turns both off and a publish is the blob publish it was. Collection alone, with packs off, still changes nothing.

Not changed: the sizes, the linger (50 ms), the collector, the formats; Java readers read packs through the same ledger.

## Acceptance criteria

- AC-1: with no variable set, a node's configuration packs (default sizes) and collects; `OSS_NODE_PACKS=false` gives no packs.
- AC-2: `OSS_NODE_PACK_COLLECT=false` with packs on packs and does not collect; collection alone changes nothing.
- AC-3: the setting's registry default is `true`.
- AC-4: on the commit cost rig, node packs with the collector against the defaults: PUT-class and total requests no higher in steady writes, takeover and opening, and write p99 within 5% (evidence run, [commit-cost-soak](../commit-cost-soak/VERIFIED.md)); first open of 1,000 shards within 1.05x of blobs ([pack-first-search](../pack-first-search/SPEC.md)).

## Test plan

Unit tests in `boot/config/pack_tests.rs` and beside the setting, written first and seen failing; the existing blob-mode node tests that count blob PUTs set `OSS_NODE_PACKS=false` and keep pinning the old behaviour; the packed behaviour is held by the writer_packs and pack soaks, which already run both modes.

## S3 request budget

Per publish: one pack PUT shared across the node's shards instead of a blob PUT per segment; collector requests as [pack-collector](../pack-collector/SPEC.md) (per node and bytes, one marked LIST per departed node). Idle indices make none.

## Switch

The existing one, now on by default; `OSS_NODE_PACKS=false` restores the blob placement. Needs the owner's go.

## Risks

Every lone publish waits the 50 ms linger before it is visible to readers: write acknowledgement is unchanged (p99 254.4 ms against 253.7 ms measured), freshness of an isolated refresh is 50 ms later. Search at scale of packed shards is measured only at open, not in a query soak. Numbers are from the emulator and provisional.
