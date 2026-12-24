# 0218: A Rust node joins a stock OpenSearch cluster through composed planes, then hosts serverless and EBS indices in it

**Status:** Accepted after independent review, 2026-12-24. Two subagent reviews, one on feasibility against the Java source and one only on whether serverless mode can break, both answered "accept with changes" and agreed with the proposed option on D1 to D5, so no tie-break was needed. Their changes are in the text; "Changes after review" lists them.

## Goal

Huy (2026-12-24): add node modes that are a closer port of stock OpenSearch, with non-serverless indices and stock-compatible cluster state management, built by composition and shared logic instead of mode checks everywhere, without breaking serverless mode. The goal: **drop one or two Rust nodes into an existing stock cluster, then add serverless (`hybrid`) or `ebs` indices to it, or switch an index to one of them, seamlessly.**

Stated as one checkable end state:

> A stock OpenSearch cluster of Java nodes, on a supported version (3.10.0 first, each further version by its own fixtures) and using document replication, gains a Rust node with no change to the Java nodes, their plugins or their settings. The Java cluster manager publishes to it and allocates shards to it, and `_cat/nodes`, `_nodes/stats` and `_stats` through a Java node answer with no partial failure. An index created with `index.serverless.storage.mode: hybrid` is placed on Rust nodes and answers bulk, get and search through any node of the cluster, and health is green with a single Rust node. An existing stock index becomes `hybrid` without a client seeing an error or losing an acknowledged write. A serverless cluster (no `stock` setting anywhere) behaves exactly as it does today, request for request.

Each phase below has its own checkable criterion. The last phase, a Rust node that can be the cluster manager, turns the same parts into an all-Rust stock cluster.

## Context

### What exists

- **Serverless mode** has no cluster manager. Membership is node leases and a heartbeat ring (ADR 0015, 0105, 0113). Placement is rendezvous over membership. Index metadata is per-key registers in the bucket or the state role (ADR 0007, 0908). Fencing is a conditional write on shard heads, the write log and commit registers. `GET _cluster/state` is drawn from leases and descriptors with `version: -1` (`crates/node/src/cluster_state_route.rs`).
- **Seams and providers** (ADR 0197, `docs/providers.md`): a `Seam` names a trait, a key and providers chosen once at start. `membership` and `blob_store` are the two today.
- **The OpenSearch native transport** is ported (`oss-transport`, ADR 0016): handshake, frames, the 3.10.0 wire version. Today it carries only the Java serverless shell's `internal:serverless/*` actions.
- **The EBS mode** shows how a second index mode was added. The decision "is this index on node disks?" is a boolean read from the descriptor. `oss_format::on_node_disks` and `off_hybrid` are called at 38 sites outside tests, and about 60 non-test files branch on EBS (`grep -rln 'on_node_disks\|off_hybrid\|\bebs\b' crates/*/src`). That is the pattern this ADR replaces before it adds a third mode. Doing a third mode the same way would put a three-way branch at each of those sites.

### What stock does

Stock (OpenSearch `main`, `server/src/main/java/org/opensearch/`):

- `cluster/coordination/Coordinator` elects a cluster manager (pre-vote, join, term), and `Publication` publishes each new `ClusterState` to every node in two phases (publish, then commit after a quorum of cluster-manager-eligible nodes). A follower applies through `ClusterApplierService` and acks. `FollowersChecker`, `LeaderChecker` and `LagDetector` remove dead or lagging nodes.
- `ClusterState` holds `Metadata` (index metadata, templates, persistent settings, customs), the `RoutingTable`, `DiscoveryNodes` and `ClusterBlocks`. It travels as full state or as a `Diff` in Java's `StreamOutput` form.
- `AllocationService` with its deciders and `BalancedShardsAllocator` assigns shards. Data nodes report through `ShardStateAction` (`internal:cluster/shard/started`, `.../failure`).
- On join the manager runs `ensureMajorVersionBarrier`, `ensureNodesCompatibility` and `ensureIndexCompatibility` (`JoinTaskExecutor`), and `ValidateJoinRequest` sends the full compressed `ClusterState`, which the joining node must decode. Metadata and cluster-state customs are written with `writeNamedWriteable` and have no length prefix, so a node that cannot decode one custom (a plugin's, a persistent task's params) cannot join or apply. The manager writes state at the lower of the two nodes' versions.
- An existing primary is placed only on a node that reports an in-sync allocation id through `internal:gateway/local/started_shards[n]` (`PrimaryShardAllocator`), and replicas are matched through `internal:cluster/nodes/indices/shard/store[n]`. The manager, not the primary, adds an allocation id to the in-sync set when it gets `shard/started` (`IndexMetadataUpdater`).
- Stock accepts only registered settings: an unknown index or cluster setting such as `index.serverless.storage.mode` is refused by the Java manager unless a plugin registers it. Group settings such as `index.routing.allocation.require.<attr>` accept any attribute name.
- A stock index lives on local disk: an `InternalEngine` over Lucene, a per-shard translog, primary-replica document replication with sequence numbers and a global checkpoint (`ReplicationTracker`), and peer recovery (`RecoverySourceHandler`, file phase then operations phase).
- A pattern (not a mechanism to reuse, since it needs remote-store nodes with repository attributes) for moving an index's storage while it serves: remote-store migration (`node/remotestore/RemoteStoreNodeService`, `RemoteStoreMigrationAllocationDecider`, `remote_store.compatibility_mode: mixed` plus `migration.direction`).

### Forces

- **Scalability beats compatibility** (Huy, 2026-12-04). Stock cluster state is one state published to every node. It holds thousands of indices, not 100M. The serverless mode stays the answer for the tenant fleet. Stock mode is for a cluster that already is a stock cluster, and for its migration.
- The S3 request rules, bounded memory, fencing by conditional write, and settings persisted, not in the environment (ADR 0191), all still bind every `hybrid` and `ebs` index, whichever mode runs it.
- "No messy if/else": a mode is chosen once, at one place, and every other line of code calls a trait.

## Decision

### 1. A node is a composition of planes, chosen once

A node is assembled from a `NodeProfile`, built in one function (`crates/node/src/boot/profile.rs`) from the node's settings at start. Nothing after assembly asks which mode it is in.

| Plane | Trait (what callers see) | `serverless` provider (today's code behind it) | `stock` provider (new) |
|---|---|---|---|
| Coordination: who is in the cluster, who is alive, how a change reaches nodes | `Coordination`: `members()`, `watch()`, `local()`, `submit(change)` | leases, heartbeat ring, change stripes, state-role feed | Zen2 follower: join, apply each published `ClusterState`, ack; checkers |
| Catalog: index metadata, aliases, templates, data streams | `Catalog`: `descriptor(index)`, `create`, `put_mapping`, `update_settings`, `aliases`, `templates` | `oss-meta` registers (bucket or state role) | reads the applied `ClusterState.Metadata`; writes are transport requests to the cluster manager (`indices:admin/create`, `indices:admin/mapping/put`, ...) |
| Directory: which nodes serve a shard, for read and for write | `ShardDirectory`: `writer(shard)`, `readers(shard)`, `on_change` | rendezvous over membership, shard heads | the applied `RoutingTable` |
| Cluster settings | `ClusterSettingsStore` | the cluster config register | composite: stock keys go to the manager's persistent settings, `serverless.*` keys stay in the cluster config register (stock refuses unknown keys) |
| Index engines | `EngineRegistry`: storage mode to `Arc<dyn IndexEngine>` | `hybrid`, `ebs` | `hybrid`, `ebs`, `stock` |

The mode is the node setting `serverless.node.coordination`, `serverless` (default) or `stock`, a row of `names.tsv` (ADR 0217). It is node-local and bootstrap-scoped because it decides where the cluster state itself comes from, the one case ADR 0191 keeps in node configuration. In `stock` mode the node reads stock's own `node.roles`, `node.attr.*` and `cluster.initial_cluster_manager_nodes` as stock does. In `serverless` mode `cluster.name` and `discovery.seed_hosts` keep their current meaning (`names.tsv`), roles still come from `serverless.node.roles`, and `node.roles`, `node.attr.*` and `cluster.initial_cluster_manager_nodes` are warned about and ignored, never refused.

It is **one** `Bootstrap` seam in the ADR 0197 registry, `coordination`, whose provider builds the whole profile: only two combinations of planes are valid, and the provider is the one place that knows it. The `serverless` provider wraps today's seams unchanged: `membership` keeps its key `serverless.membership.provider`, its `Cluster-at-start` scope, its providers and its start-up line, and the catalog keeps its blob or group backend under the formation record. A test holds a serverless node's seam lines to today's lines plus `coordination runs serverless`.

### 2. An index engine is resolved once per index, and composes shared parts

```text
trait IndexEngine {
    fn caps(&self) -> EngineCaps;                 // pit, scroll, clone, snapshot, copies, ...
    fn open_writer(&self, shard, ctx) -> Result<Box<dyn ShardWriter>>;
    fn open_reader(&self, shard, ctx) -> Result<Box<dyn ShardReader>>;
    fn recovery(&self) -> &dyn Recovery;           // how a new copy is made
}
```

The engine is looked up from the descriptor's storage mode when an index is opened, and the shard holds the `Arc`. The trait and registry live in `crates/node/src/engine/`, above reader and writer, because an engine opens both. Lower crates (`oss-reader`, `oss-meta`, `oss-replication`) never see the trait: they are handed `EngineCaps`, plain data defined in `oss-format`, where `on_node_disks` is defined today.

**Hot-path cost.** `dyn` dispatch happens once a shard operation (a write-log slot, a shard search, an open), never per document, term or posting. `Durability` is called once a write-log slot. `Catalog::descriptor` returns the same cached `Arc` as today, with no new allocation and its `// ALLOC:` bounds unchanged. The reader's query phase stays generic over its directory, so the blob-backed directory of `hybrid` does not become a `dyn` call a read. Each engine is a composition of the same parts, differing only in three plugs:

| Part | Shared by every engine | `hybrid` | `ebs` | `stock` |
|---|---|---|---|---|
| Parse, map, analyze | `oss-doc`, mappings, analyzers, ingest | same | same | same |
| Build segments | lucene-rust `IndexWriter` through `oss-writer` | same | same | same |
| Query and fetch phase | `oss-reader` over any lucene-rust `DirectoryReader` | same | same | same |
| **Durability** (when is a write acked) | trait `Durability` | node write log, one PUT a slot | quorum log, ADR 0901 | per-shard translog plus in-sync replicas, ported from `index/translog` and `ReplicationTracker` |
| **Commit store** (where a published commit lives, and its fence) | trait `CommitStore` | commit register plus segment blobs in the bucket | holders plus state store, ADR 0900 and 0907 | the shard's local Lucene directory; fence by primary term and allocation id |
| **Copier** (how a new copy gets the files) | trait `ShardCopier` (ADR 0900) | relay through the bucket | peer pull | stock peer recovery: file phase through the same copier, then translog operations |

EBS mode is moved onto this shape first (phase 0). The 38 `on_node_disks` and `off_hybrid` sites become calls on the engine or reads of `EngineCaps`. That is the proof the seam carries two engines before a third is added. `EngineCaps` must not become the new branch: outside the engines it is read only where a request is refused (a PIT on an `ebs` index) and by the registry, and the check in section 6 holds that.

Coordinator, REST, reduce, plugins, security and the compatibility suite sit above these traits and do not change between modes: one `_search` handler, one `_bulk` handler.

### 3. A serverless or EBS index inside a stock cluster

The Java cluster manager stays the authority for the index's name, settings and mappings, and decides which Rust node is its writer. The bucket stays the authority for its data and fences its writes.

- **Marker.** The Java manager refuses `index.serverless.storage.mode`, so the stored form is a setting it accepts: `index.routing.allocation.require.oss_storage_hybrid: true` (or `..._ebs`). Rust nodes carry `node.attr.oss_storage_hybrid: true` and `node.attr.oss_storage_ebs: true`, so stock's own `FilterAllocationDecider` places those shards only on Rust nodes. Rust nodes also carry the cluster's awareness attributes, or forced awareness refuses them. A create through a Rust node accepts `index.serverless.storage.mode` and writes the marker. The **stock** `Catalog` alone maps the marker back to the storage mode; the serverless `Catalog` keeps reading those keys as plain routing settings, so a snapshot restored from a stock cluster never changes mode by itself.
- **The marker is guarded.** A user or an ISM `allocation` action can rewrite `index.routing.allocation.require.*`. The stock `Catalog` treats a removed marker on a `hybrid` index as an error, never as "now stock", and a Rust node refuses a peer-recovery source request for a `hybrid` shard with a named failure, so a Java node never receives a half copy.
- **Other index settings.** The Java manager refuses every other `index.serverless.*` setting too. They are kept in the index's bucket descriptor, keyed by index UUID, behind a composite index-settings store that mirrors the cluster-settings one. `GET _settings` through a Rust node shows both; through a Java node it shows the stock keys and the marker.
- **Copies.** The primary is the serverless writer. A stock replica of a `hybrid` index is a serverless reader: it opens commits from the bucket and takes pushed tail records. It never receives document replication; every replication request (`[s][r]`, checkpoint and retention-lease syncs, refresh and flush) starts at the primary, which is Rust. A reader sends `shard/started` once it has opened the current commit, and the manager adds it to the in-sync set as stock does. A `hybrid` index is created with `auto_expand_replicas: 0-all`, which honours the filters, so one Rust node is green.
- **Gateway answers.** Rust nodes answer `internal:gateway/local/started_shards[n]` and `internal:cluster/nodes/indices/shard/store[n]` for `hybrid` shards from the bucket's head and commit register, reporting the in-sync allocation ids, so the manager can place a primary whose only copy was lost.
- **Fencing is unchanged.** A Rust writer still takes the shard head by CAS and appends through the conditional-create write log. The primary term is an extra check supplied by the stock `ShardDirectory`; the serverless directory supplies none, and the `hybrid` and `ebs` engines hold no primary-term code (a test). A Java manager that wrongly names two primaries cannot get two writers into the bucket.
- **Takeover.** A Rust node whose process dies is removed when its connection drops (about 1 s); a hung one by the follower checks (up to about 30 s with stock defaults: 1 s interval, 10 s timeout, 3 retries). Then a gateway fetch round places the shard on another Rust node. A `hybrid` index is created with `index.unassigned.node_left.delayed_timeout: 0`. Serverless mode takes about 4 to 6 s; the difference is the cost of letting the stock manager decide.
- **Membership.** In `stock` mode the Rust nodes use no leases. The cluster state's `DiscoveryNodes` is the membership, and the heartbeat ring is not started.
- **EBS** needs Rust nodes in three zones for its quorum log (ADR 0901). With fewer, an `ebs` create is refused with that reason. `hybrid` works with one Rust node and a bucket.
- **Cost.** A `hybrid` index in a stock cluster makes the same requests per operation as in a serverless cluster. Applying a published cluster state reads the bucket only for an index whose metadata changed in it, at most one descriptor-sized read each, never per publication. An idle index still makes no requests.

### 4. Switching an index from stock to serverless

1. **Reindex and alias swap** (available once phase 2 lands): `_reindex` into a `hybrid` index, then one `_aliases` call. It is seamless for clients that use the alias, and needs nothing new.
2. **In place** (phase 5), following stock's remote-store migration: a Rust node gets a stock replica by peer recovery, takes the primary by stock relocation (writes continue through the hand-off), writes its Lucene files as serverless segment blobs plus a commit register, then a settings update swaps the marker. From the next commit the `stock` engine is closed and the `hybrid` engine opens the same shard. Operations after the converted commit are replayed into the node write log before the switch is acked. Before the first write that is only in the write log, the primary fails every non-Rust copy through `shard/failure`, so no Java replica keeps expecting document replication. The reverse direction is out of scope.

### 5. Phases and what each must show

| Phase | Delivers | Checkable criterion |
|---|---|---|
| 0. Composition spine | `EngineCaps` resolved in one place, every site asking for a capability, the writer's index info carrying the caps, the check in section 6 (amended 2026-12-24: `NodeProfile`, `EngineRegistry` and `IndexEngine` are built with their second implementation, the stock provider, as the first slice of phase 1, so the trait is shaped by two engines rather than guessed) | No `on_node_disks`, `off_hybrid` or storage-mode read outside the check's allowed files; every existing test passes with no assertion edited; `docs/request-budgets.md` rows unchanged |
| 1. Stock member | `oss-cluster-state` (state, metadata, routing, nodes, blocks, diffs, every custom present in the target cluster, Java wire at the cluster's version, XContent), Zen2 follower side, the nodes-level and broadcast actions every member answers (`cluster:monitor/nodes/*`, `indices:monitor/*` and `indices:admin/refresh`/`flush` broadcasts, the cluster info service's disk stats), a coordinating-only Rust node. An unknown custom is refused at join with a named reason | In a rig of 3 Java 3.10.0 nodes with a typical plugin set (security, k-NN, ISM), the Rust node joins, applies 1,000 publications with diffs, survives a manager failover and leaves; `GET _cluster/state` on it equals the Java manager's after normalising; `_cat/nodes`, `_nodes/stats` and `_stats` through a Java node have no failure; recorded Java fixtures round-trip byte for byte |
| 2. Shard-level wire | Java codecs for bulk shard, get, search query, fetch and can-match requests and results, both directions, for the DSL and aggregations the reader serves; the rest refused with a named shard failure | A Rust coordinator searches and bulks stock indices on Java nodes, and a Java coordinator does the same against a Rust shard; answers equal the Java-only cluster's |
| 3. Stock engine | `oss-stock-engine`: local engine, translog, sequence numbers, global checkpoint, document replication, peer recovery with Java nodes both ways, primary promotion | A Rust data node holds stock primaries and replicas next to Java nodes; killing either side loses no acknowledged write (the mixed-fleet ledger); recovery from a Java primary and to a Java replica both pass |
| 4. Serverless indices in a stock cluster | section 3 | `hybrid` index created through a Java node lands on Rust nodes, health green, bulk and search through any node; request counts equal a serverless cluster's for the same steps; a killed Rust writer's shard is served again with no acknowledged write lost, including when the only copy is lost and no replica exists |
| 5. Switch | section 4, then `ebs` with three zones | A stock index turns `hybrid` while a writer and a reader run against it, with no error and no lost write |
| 6. Rust cluster manager | election and publication (Zen2 leader side), `AllocationService` and deciders, metadata services, gateway persistence | A Rust node elected cluster manager of the mixed cluster; then a cluster of only Rust nodes in `stock` mode passes the stock REST YAML suites the compatibility suite runs |

Phases 1 to 3 are the drop-in node: a Rust node with the `data` role must be able to hold any stock shard the Java manager gives it, or the manager will mark it failed. Before phase 3, a Rust node joins without the `data` role. Phase 4 can be tried earlier on a test cluster only with `index.routing.allocation.exclude.oss_storage_hybrid: true` set on every stock index, which is not seamless and is not the goal. A catch-all template cannot do it: one composable template applies to an index, the highest priority, so a catch-all exclude is silently shadowed. The owner's end state, a dropped-in data node that then takes serverless indices, therefore arrives after phase 3. Phase 1 targets document-replication clusters; remote-store and remote-publication clusters need matching repository attributes (`JoinTaskExecutor`) and come later.

New crates: `oss-cluster-state` (layer 2, sans-IO data and codecs), `oss-stock-wire` (layer 2, sans-IO codecs of the shard-level requests and results of phase 2), `oss-coordination` (layer 2, sans-IO Zen2 with a deterministic simulation like `oss-state`'s), `oss-stock-engine` (layer 3, beside reader and writer, depends on neither), later `oss-allocation` (layer 2, pure). Each is ported with a `port-map.tsv` naming its Java source at the pinned commit of each supported version, and each is behind the Cargo feature `stock`, off by default.

### 6. Why serverless mode cannot break

1. **Default unchanged.** `serverless.node.coordination` defaults to `serverless`, and that profile is today's wiring behind the new traits. No serverless setting, route, request count or response changes.
2. **Not built, not reachable, and tested that way.** Stock crates are behind the `stock` feature, off by default. Today tests, coverage and mutants run with `--all-features` (`scripts/coverage.sh`, `scripts/mutants.sh`) and the per-role builds are only `cargo check` (`scripts/gate.sh`), so phase 0 adds to `gate.sh` and CI a `cargo test -p oss-node --no-default-features --features reader,writer,coordinator` step that runs the request-count, idle and depth tests on a build without `stock`, and adds `stock` combinations to the per-role check loop. The `--all-features` runs keep the coverage floor over the stock code. `cfg(feature = "stock")` appears only in the profile and registry files. A test asserts a `serverless` node's handshake and action table are byte-identical to today's: it registers no stock transport action (`internal:cluster/coordination/*`, `internal:cluster/shard/*`, `internal:index/shard/recovery/*`, `internal:gateway/*`) and no stock-only route, a stock action sent to it gets today's unknown-action error, and `WireVersion::ACCEPTED` is unchanged for it.
3. **The refactor is held by the existing tests.** Phase 0 changes serverless code, and that is the risk. Before its first slice, golden-response tests pin a serverless node's `_cluster/state` (`version: -1`), `_cat/nodes`, `_cluster/health`, `_nodes` and `_cluster/settings`, the answers "one handler for every mode" is most likely to change unseen. Each slice then changes no test assertion (test diffs touch only imports and constructors); passes `scripts/check-budgets.py`, `an_idle_index_makes_no_requests` (`crates/node/tests/it/search.rs`), the round-trip depth tests and the EBS tests that pin zero or exact object-store requests; keeps the 95% line floor and passes the incremental mutation sweep on the moved code; and passes the existing mixed-version tests with an older serverless binary on the same bucket. A soak before and after, on the same machine as the `rust-performance` skill says, shows write p99 within 5%, no search p99 regression and no new allocations a request (provisional numbers). No phase-0 slice adds a request.
4. **A mode check is a predicate.** A new tree check, `check-mode-branches`, refuses, outside `crates/node/src/boot/profile.rs`, `crates/node/src/engine/`, `crates/format/src/storage_mode.rs` (the definition) and the setting's validation in `crates/node/src/descriptor_routes.rs`: the identifier `STORAGE_MODE_KEY`; the string literal `"index.serverless.storage.mode"`; calls `on_node_disks(` and `off_hybrid(`; the literal `"serverless.node.coordination"`; a `match` on `NodeProfile`; `cfg(feature = "stock")`; and reads of `EngineCaps` outside the refusal sites it lists. It starts with today's sites as an allow-list that can only shrink, and gets a planted violation in `scripts/selftest-checks.py` and a row in `docs/mechanical-gates.md`.
5. **A bucket knows its mode, at no cost to serverless.** A `stock` node appends `+stock` to the formation record's value (`FORMED`, `crates/node/src/settings/formed.rs`), as `+members` and `+shards` are appended today (`crates/node/src/boot/formation.rs`). A missing suffix means `serverless`, so a serverless node reads and writes nothing new: no added request, no added write on upgrade. An older binary compares the whole record and so refuses a stock bucket, and a `stock` node refuses a bucket formed without the suffix. Fencing would keep data safe anyway, but heads would flap.
6. **Fencing and durability are unchanged** for `hybrid` and `ebs` in both modes (section 3). The stock primary term is an extra check, never a replacement.
7. **Scope of the invariants.** The S3 rules bind the `hybrid` and `ebs` engines in both modes. The `stock` engine keeps a per-shard translog on local disk, which makes no S3 request, so when phase 3 lands "one write log per node" is restated in AGENTS.md as binding the bucket-backed engines. That only narrows its scope; nothing changes for `hybrid` or `ebs`. Stock cluster state publication is never added to serverless mode.

## Decisions for the double review

- **D1. Drop in by wire compatibility, or by a bridge plugin on the Java nodes.** Wire compatibility is the proposal: Huy asked for a node dropped into a stock cluster, and a plugin means a rolling restart of every Java node. A bridge plugin (register `index.serverless.*`, a decider, an action filter) is simpler but not a drop-in. The real cost of wire compatibility is that every custom in the target cluster must decode.
- **D2. The marker for a serverless index in a Java-managed cluster.** Proposed: the `index.routing.allocation.require.oss_storage_*` form, which stock accepts and places correctly with its own decider. The alternative needs a Java plugin.
- **D3. Order.** Proposed: member, then shard wire, then stock engine, then serverless indices, so the first `data`-role Rust node is a real drop-in. The alternative is serverless indices first, with explicit excludes on every stock index.
- **D4. Port Zen2 for the cluster manager (phase 6), or run cluster state on the state role's Raft.** Proposed: port Zen2, because a Rust manager must interoperate with Java cluster-manager-eligible nodes, and only Zen2 speaks to them. The state role stays the serverless and EBS metadata store.
- **D5. One profile setting, or each plane its own setting.** Proposed: one setting, because only two combinations are valid.

## Consequences

- **Easier:** a third engine or a fourth plane provider is added by implementing a trait and adding one registry line. EBS code gets simpler in phase 0. Stock users get a migration path that does not need a new cluster.
- **Harder:** phase 1 and 2 port a large part of Java's wire (cluster state and its customs, shard-level requests and results, aggregation results). It is versioned: the Rust node announces the cluster's version and decodes that version's wire, starting with 3.10.0. A Java rolling upgrade to an unsupported version stops at the Rust node (`ensureIndexCompatibility`, `NodeVersionAllocationDecider`), so every stock version we follow is a fixture set recorded from it.
- **Rules out:** stock cluster state in serverless mode, cluster-wide tables in serverless mode, and stock-to-serverless switching that bypasses the bucket fence.
- **Open:** plugins that keep state in system indices on stock (ISM, alerting, security) and in registers on Rust need a rule for a mixed cluster, decided at phase 4. Snapshots of `hybrid` indices in a stock repository follow the stock-repository interop already planned (R14.8).

## Changes after review

- Feasibility review: supported versions named and the wire taken at the cluster's version; every custom must decode, unknown ones refused at join; gateway actions answered for `hybrid` shards and in-sync ids added by the manager on `shard/started`; nodes-level and broadcast actions in phase 1; a home for the other `index.serverless.*` settings; the marker guarded against rewrites, awareness attributes carried; Java replicas failed before the switch's first log-only write; `auto_expand_replicas: 0-all` for a single green Rust node; failover by disconnect and by checks; document-replication clusters first; the template-shadowing reason in D3; `EngineCaps` reads held by the check.
- Serverless-safety review: a test run without `stock`, since today's tests all run with every feature; `EngineCaps` in `oss-format` and the engine in `oss-node`, so layering holds; the check's patterns listed; the formation record as a suffix, costing serverless nothing; one `coordination` seam wrapping today's seams unchanged; golden responses before phase 0, assertions unedited, named gates, coverage and mutants, mixed-version tests; hot-path cost stated; no primary-term code in the `hybrid` and `ebs` engines; marker mapping only in the stock catalog; stock node keys ignored by a serverless node; handshake and action table unchanged.
