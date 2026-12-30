# Several serverless clusters behind one endpoint

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) section 9's named gap: "several serverless clusters behind one endpoint need a name-to-cluster directory". Route nodes of every cluster must agree which cluster holds a name, at zero S3 requests a lookup, so a name is never created twice.

## Change

Decided by two reviews and a tie-break on the third question (`/mnt/project-files/stock-mode/unlisted-gaps-options.md` and `unlisted-slot-map-options.md`, "Decision"):

- **Tenant key.** A name's tenant key is its prefix before the cluster's separator. A name without the separator has the whole name as its key. A data stream's backing index `.ds-<stream>-<generation>` takes its stream's key.
- **Slot.** The key is hashed into one of 16,384 slots, a format constant.
- **Slot map.** Persisted cluster settings in every cluster, written alike by an operator or a tool:
  - an epoch;
  - the separator;
  - slot ranges, each naming its owner and, while it moves, its target;
  - the origins of the clusters it names.
- **Self.** Each cluster's own id is a set-once setting.
- **Request path.** A route node consults the map before its catalog:
  - a name in a foreign slot is forwarded to the owner, with no catalog read and no question to Java;
  - a name in its own slot takes today's path.

Built in slices:

1. **Settings and the slot function** (this slice, AC-1 to AC-6). The settings, their checks, and the pure function from name to owner. Nothing routes by them yet.
2. **Forward to the owner** (AC-7 onward, later). The hop marker carries the epoch and a fingerprint of (slot count, separator). A non-owner answers 409 moved, and the sender answers 503 with a retry. Only the owner asks Java. Creates in a moving range, or in a range gained within a pause, answer 503.
3. **Refusals** (later). Refused when they span clusters:
   - patterns, `_all` and lists;
   - `_msearch`, `_mget` and `_bulk` items;
   - aliases across owners;
   - resize, reindex and restore targets on another cluster.
4. **Slot moves** (later). These run on the release copy machinery. A health scan of the catalog runs when a map loses slots, and the epoch and digest are exposed.

Not changed: with `serverless.clusters.slots` unset (the default), nothing reads these settings, and a route node is today's node.

## Acceptance criteria

- AC-1: `serverless.clusters.slots` holds `<epoch>;<separator>;<ranges>`.
  - The epoch is a whole number of at least 1.
  - The separator is empty or 1 to 8 of `-_.~`.
  - The ranges, separated by `;`, each read `<lo>-<hi>=<owner>` or `<lo>-<hi>=<owner>><target>`. Together they cover slots 0 to 16,383 in order, each exactly once, in at most 1,024 ranges.
  - Each cluster id is 1 to 32 of `a-z0-9-`, and a target differs from its owner.
  - Any other value is refused 400 naming the setting.
- AC-2: `serverless.clusters.origins` holds `<id>=<origin>` pairs separated by `,`, at most 64. Each origin has the scheme `http` or `https`, a host and a port, and no path or userinfo. An id appears once. `serverless.clusters.self` is a cluster id. Any other value is refused 400.
- AC-3: An update that writes these settings is judged against the register's value in the same attempt that swaps it, and refused 400 with nothing written when any of these holds:
  - `self` changes once set;
  - the slots' epoch does not rise while the value changes, the separator changes once a map exists, or the map is removed once set;
  - a moving slot changes its target, or finishes at its target and starts another move, in one write: a move ends at its target or back at its owner before another starts;
  - a slot's new owner is neither its old owner nor its old target;
  - the map names a cluster that `origins` lacks, or is set while `self` is unset or missing from `origins`.
  - A first map may give any slot to any cluster it names. So may a map replacing a held value that no longer reads, so a broken register can be mended, though it still raises the epoch and keeps the separator where those still read.
  - The epoch is at most 2^53. A map written at 2^53 can never change again, so a tool raises the epoch by one each change.
  - Every refusal names `serverless.clusters.slots` or the setting it concerns.
  - The three settings are admin-only under security, and a snapshot restore never writes them: a snapshot's map and id are another time's or another cluster's.
- AC-4: A name's tenant key is the part before the first occurrence of the separator when that part is not empty, otherwise the whole name. A name starting `.ds-` is first cut to its stream: without the prefix and its last `-` part (OpenSearch's `.ds-<stream>-<generation>`), so a stream and its backing indices share a key.
- AC-5: A key's slot is FNV-1a 64 of its UTF-8 bytes modulo 16,384. The test pins five keys' slots, so a change to the function fails it. The owner and target of any slot are found in the map without allocating.
- AC-6: The settings are dynamic and registered on every node that serves the cluster settings update route, so `GET _cluster/settings?include_defaults=true` shows them. No new environment variable is read.

## Test plan

- AC-1, AC-2: a table of good and refused values through the setting's check.
- AC-3: the judge over pairs of register values. Each refusal is seen failing with its rule removed. A server test writes a map, then a map whose epoch did not rise, and is answered 400.
- AC-4, AC-5: pure-function tests with pinned slots, and a counting-allocator test of the lookup.
- AC-6: a booted node shows the settings among the defaults, and its update route judges a written map.

## S3 request budget

Unchanged. The settings ride each node's existing cluster-register read. An update makes the same one GET and one conditional PUT as any settings update.

## Switch

None. The map does nothing until slice 2 routes by it, and it does nothing while unset.

## Risks

- A tenant is the smallest unit that can move. At about 10M tenants, a slot holds about 610 tenants, and one hot tenant cannot be split.
- Clusters whose maps differ briefly during a rollout disagree. The epoch, and slice 2's 409 moved, resolve this. A tool writes the new owner first, then the old owner, then the rest.
- A cluster whose map fell behind cannot jump to the others' epoch in one write when a slot moved through it: the judge compares only with the cluster's own last map. The tool writes every intermediate map to every cluster, in order.
- System and dot-prefixed indices (`.kibana`, `.plugins-*`, `.opendistro-*`) get a slot like any other name. Slice 2 must decide whether they stay local.
- The Java serverless shell reads the same register. It ignores `serverless.*` keys as it does `serverless.stock.*` today, which is to be confirmed when the shell runs beside it.
