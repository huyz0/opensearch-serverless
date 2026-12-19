# 0908: EBS mode keeps index metadata and membership on the state role, not in a system index or the bucket

**Status:** Accepted for the branch `feature/ebs-mode`, 2026-12-18, after two independent reviews (see "Review"). Huy asked for one ADR comparing the two ways to take index metadata off the object store (the `state` role against a system index), together with membership from the Kubernetes API or seeds and gossip.

## Context

[ADR 0900](0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) moved an `ebs` index's segment bytes and write log onto node disks. Everything else it stores still goes to the bucket, as registers or blobs reached through `BlobStore` directly, not through the `StateStore` seam:

| Family | Keys | How it is written | Rate |
|---|---|---|---|
| Names and descriptors (mappings, settings, uuid) | `indices/<name>` | register create, CAS, delete | admin: create, delete, mapping and settings change |
| Tombstones and their hour markers | `tombstones/<hour>/<name>` | `put`, one ordered LIST walk to sweep | a delete |
| Change stripes (what changed, for caches) | `index-changes/stripe-NN` (16) | register CAS | every catalog change |
| Aliases, templates, data streams, security doc sets, repositories, pipelines | their own prefixes | registers, `put`, prefix LISTs | admin |
| Cluster settings | `cluster/config/*` | register CAS | admin |
| Transport secret (signs every node-to-node call, the state role's included) | read at boot by `TransportSecretStore` (`crates/node/src/boot/mod.rs`) | register | rotation |
| Shard heads | `shards/...` | register create and CAS (ownership fencing) | a take, a hand-over |
| Commit registers (manifests) | `<index>#<uuid>#<shard>/manifest` | register CAS | every publish |
| Reclaim queue, PIT states, lifecycle markers | `reclaim/`, `pit-states/`, ... | `put`, `create_if_absent`, LIST by minute | a delete, a PIT |
| Node leases, members index, digest | `lease-<id>`, `cluster/members/` | register CAS | 3 swaps and about 6 reads a node a minute (ADR 0113 table) |
| Quorum log ensembles, holdings, pending repairs | `cluster/log-ensembles/`, `cluster/holdings/v2/` | through `StateStore`, on the bucket | an epoch, a placement change |
| Plugin registers | schedules, monitors, alerts, AD marker, ip2geo | `StateStore`; `serverless.state.backend: group` puts them on the state role | plugin admin |

Membership today is two things (ADR 0105, 0113). **Discovery** (who might exist, where) is already pluggable: `serverless.membership.provider` is `s3-lease`, `kubernetes` (pods behind a headless service) or `plugin:<id>`, and since 2026-12-18 a node pulls its fleet view from a peer first (`serverless.lease.peer_view`). **Liveness and the takeover gate** rest on the S3 lease registers: a successor may take a shard once the owner's lease has expired or been revoked by CAS. In the default `serverless.lease.heartbeat: verdict` mode a k=3 heartbeat ring with indirect probes revokes an unexpired lease early (`lease/early_revoke.rs`, `Membership::revoke_dead` in `lease/dead.rs`, `LivenessOracle::revoke` in `lease/oracle.rs`), so a failure detector already decides *when* a takeover starts. Safety never rests on it: the CAS on the lease, the shard head, the quorum log's seals and the commit register fence the old owner. The lease also names the write-log epochs a successor replays, and holders self-fence when they cannot renew (`lease/self_fence.rs`).

The `state` role ([ADR 0902](0902-the-state-role-is-a-raft-group-of-registers.md) to [0906](0906-the-state-role-splits-its-keys-into-ranges.md)) is built: hand-written Raft under deterministic simulation, WAL and snapshots, member change one server at a time, ordered ranges with split, a poll change feed, a client over the signed transport, voters from settings, a seed list (`serverless.state.join`) or Kubernetes pods (add-only). Its registers pass the same conformance kit as S3 registers. What it does **not** have yet matters for this ADR:

- **Every range sits on the same voters.** Data groups copy group 1's voters (`state_role/members_driver.rs`), at most 7 (`MAX_VOTERS`). Nothing places a range on a subset of nodes, so each voter holds the whole register set in memory.
- **Bounds:** a group's byte cap is 1 GiB (`raft/types.rs` `max_bytes`, not the 256 MiB ADR 0903 planned), `serverless.state.max_groups` 64 a node, split off by default (`serverless.state.split.enabled: false`) and at 50% full when on. Idle groups do not quiesce: every group heartbeats every `heartbeat_ticks`.
- **Values:** the seam's `max_value` is 16 MiB, but a transport frame is 2 MiB (ADR 0904 T1); a snapshot scan blocks applies (ADR 0903).
- **Not built:** lease or follower reads, per-key authorization (any member may write any key), automatic removal of dead voters, migration from blob, a backup of the registers, and a refusal of mixed backends.

So an `ebs` cluster still needs a bucket. Huy (2026-12-18) wants the metadata store pluggable, raised a system index as the store for index metadata, and wants membership from the Kubernetes API or seeds and gossip.

### Requirements any choice must keep

- Every register protocol (name claims and tombstones, alias mutations, bucket joins, change stripes, shard heads, commit registers) runs unchanged: they rest on per-key create-if-absent and CAS, with an ambiguous `Err` (ADR 0900 section 2).
- Fencing stays conditional writes; no lock or lease decides ownership. Idle indices make no requests. Requests scale with nodes and bytes.
- A takeover must not wait on the store it is taking over.
- Bounded memory. Per cluster (at most 512 members, ADR 0105; the fleet at 10M tenants is about 25 clusters of 400 nodes) the registers are about 4 GB of descriptors (assumed 1 KB each, 4M indices), plus shard heads (up to 16 KB) and commit manifests (2 to 10 KB typical, up to 16,384 files, `crates/format/src/manifest.rs`): about 20 to 40 GB a cluster (estimate; G1 inventories each family's real size).
- Losing the store's quorum must not lose the catalog with no way back.
- Hybrid stays the default and changes nothing.

## Options for index metadata

**A. The `state` role.** Every register family above moves onto the range-split Raft groups through `StateStore`. Blob-shaped writes (`put`, `create_if_absent`, prefix LISTs) become register creates and swaps on the same keys.

**B. A system index.** Index metadata becomes documents in a hidden `ebs` index (`.serverless-metadata`), one document a key, written with `if_seq_no`/`if_primary_term`, read by a realtime GET, listed by search.

**C. Split.** Fencing and hot registers (heads, commit registers, leases, names, change stripes) on the state role; large, rarely written, searchable documents (mappings, security doc sets, templates, pipelines) in a system index.

| Criterion | A: state role | B: system index | C: split |
|---|---|---|---|
| Bootstrap | voters from settings, seeds or Kubernetes; the transport secret must become a bootstrap value | the system index's own descriptor, heads, commit register and log ensemble must live in a smaller store first, such as the Raft root group: solvable, but it means B needs the Raft machinery anyway | two stores, both on the bootstrap path |
| Per-key CAS with ambiguous errors (the protocols' contract) | yes, conformance kit passes | `(primary_term, seq_no)` is monotonic and quorum-log seals fence an old writer, so CAS maps, but only through the shard's one writer and with a new generation mapping for the kit | as A for fenced keys |
| Linearizable read | ReadIndex on the range leader | only a realtime GET on the current writer; readers serve refreshed state (up to `refresh_interval` stale) | as A for fenced keys |
| Who serves when the holder dies | another voter in 1 to 2 election timeouts; 2 of 3 zones keep serving | the shard's writer takeover: revoke plus seal and replay, seconds, during which **every** metadata write and realtime read on that shard stops | as A for heads; B's stall for documents |
| Prefix listing (`_cat/indices`, tombstone sweep, name prefixes) | one ordered range, usually one group | a search over shards: needs a refresh to see recent writes, and key-hash routing fans out to every shard (ADR 0900 round 2 rejected that for listings) | mixed |
| Change notification to caches | change feed per range (poll today) | none native; a search on `_seq_no` per shard, or keep the change stripes elsewhere | two mechanisms |
| Cost per change | one Raft entry: 3 fsyncs (group-committed), 2 cross-zone messages of about the value size | one quorum-log append (2 peers) plus refresh, merges and segment copies of the document: a byte ingested costs 2.3 to 9.3 bytes of copies, 3.8 rewrites at the default (provisional, `docs/specs/ebs-merge-copies/RESULTS.md`) | both |
| Memory | registers in memory; today the whole set on each of 3 to 7 voters (no range placement) | Lucene on disk, page cache | both |
| Searchable metadata (find indices by setting) | no; scan by prefix | yes | yes for the documents |
| Snapshot and restore of metadata | needs a state-role snapshot path | rides the data snapshot path once `ebs` snapshots exist (today 501) | both |
| Stock compatibility | none needed: the catalog is internal | stock users expect system indices hidden from `_cat`, refused to plain writes, excluded from wildcards; all must be built | B's work, smaller |
| Code moved | callers move from `BlobStore` to `StateStore` in `oss-meta`, `oss-cluster`, the writer's commit register (`writer/src/publish/commit_register.rs`), the reader's manifest reads (`reader/src/lib.rs`, `shard_files*`) and the node's bucket manifests and prune (`node/src/writer/{buckets,publishing}.rs`, `search_prune.rs`); a grep for register and blob calls (tests included) finds about 100 in meta, 40 in cluster, 50 in writer, 90 in reader, 200 in node, so G1 generates the exact list | the same call sites, plus a document mapping per family, a bootstrap store, system-index guards and seq_no-to-generation rules | both |

**A system index as the authority is rejected** on three grounds. Its failover is a writer takeover that stalls every metadata write for seconds; its listings are stale (refresh) or fan out to every shard; and every small metadata write is multiplied by merges and cross-zone segment copies. Its bootstrap can be solved, but only by keeping its own registers in the Raft root group, so it needs option A's machinery anyway. Stock OpenSearch keeps index metadata in cluster state, not a system index, so B buys no compatibility either. What it offers, search over metadata, can be had as a projection.

## Decision

### M1. Index metadata goes on the `state` role (option A)

- **One seam: `StateStore`.** Callers move onto the existing `StateStore` (with `BlobState` as the `blob` implementation, one call to one call), plus a small helper for blob-shaped `put` and `create_if_absent` (register create, or read-then-swap). No second seam. On `blob` the requests are today's, byte for byte; a test pins equal metered requests, as `a_hybrid_write_makes_the_same_requests_with_or_without_the_quorum_log` does for the log.
- **Which store**, a node setting read at start, the same on every node (proposed name): `serverless.state.metadata.backend: blob | group` (default `blob`). `group` requires `serverless.state.backend: group` too.
- **Mixed backends are refused, not just documented.** Two nodes on different backends would each take shard heads in their own store: two owners no CAS separates. The cluster's first `group` boot writes a formation marker in the state role, and, where a bucket is configured, a create-if-absent marker there; a node whose backend disagrees with a marker it can see refuses to boot. An acceptance test plants the mismatch.
- **The transport secret becomes a bootstrap value** with `group` (a node-local secret file or a Kubernetes Secret, per ADR 0191), since the state role's own calls are signed with it.
- **Keys unchanged**, so every protocol, format and fixture stays as it is. Values stay under the 2 MiB frame until the client chunks larger ones; families above that (security doc sets, AD checkpoints) move only once chunked.
- **Change stripes stay polled** in the first slices (16 reads a poll); a long-poll on the range feed replaces them later. Idle indices make no requests.
- **Search over metadata, if wanted later, is a projection:** a hidden index fed from the change feed, never read to decide anything. Not built here.

### M2. Membership: discovery from Kubernetes or seeds with peer pull; liveness stays leases, on the state role

- **Discovery** keeps ADR 0105's provider seam and adds a `seeds` provider beside `s3-lease`, `kubernetes` and `plugin:<id>`. Its address list (proposed `discovery.seed_hosts`, the stock key) is read before any setting can be read, so it is a bootstrap value (node yml or `OSS_*`, as AC-48 does for `OSS_MEMBERSHIP_K8S_*`). A joining node asks each seed for its fleet view (the peer-view pull already built), announces itself, and from then on pulls from a random peer each refresh. That is gossip as anti-entropy pull, bounded by the existing announce gap, with no push fan-out. It is not a membership protocol and does not decide liveness.
- **Leases, the members index and the digest move with the registers**, unchanged in format, cadence and meaning. The `verdict` heartbeat ring keeps revoking early by CAS, as today. A partitioned node is fenced as today, by the conditional writes on heads, the log's epoch floor and the commit register.
- **SWIM-style gossip as the record of liveness is rejected**, not because a failure detector may not time a takeover (the `verdict` ring already does), but because: leases on Raft remove the request cost that motivated it; without a CAS record a false suspicion causes takeover churn and nothing makes a revoke single and durable; and the lease names the epochs a successor replays, which gossip does not carry.
- **Peer view on `group`.** Its accept rule (ADR 0113) measures the age of the last S3 read; on `group` it measures the last state read. Reading N leases is N ReadIndex reads because `list` returns lengths only; G2b adds a list-with-values call and then decides whether the digest is still worth writing.
- **Root group bootstrap** from `serverless.state.voters`, `serverless.state.join` or Kubernetes pods (built), plus the transport secret above.

### M3. Failure modes and recovery

- **State quorum loss stops the cluster.** No lease renews, so every holder self-fences together; no publish, no admin change, no takeover. Today the same holds for an S3 outage, but S3's availability is not ours to engineer; the state role's is. So: voters in three zones on their own volumes, 5 voters recommended for production, and a test that loses the quorum, restores it, and checks the cluster recovers with no lost acknowledged write.
- **Backup is a precondition.** Losing every voter with no bucket loses the catalog, and `ebs` data snapshots answer 501. A state-role snapshot export (to a repository, or to a peer cluster) and a restore test must land before `group` is allowed without a bucket.
- **Migration:** none for existing `blob` clusters in this ADR; switching backends needs the cluster down and an offline copy tool (not built). The formation marker makes a wrong switch refuse instead of fork.

### M4. What still needs an object store with `metadata.backend: group`

Nothing on a running cluster that has only `ebs` indices, once the backup path exists. Hybrid indices, snapshot repositories, stock export and the S3 write log still do. A store-free node (proposed bootstrap value `serverless.store: none`) refuses every route that needs a store with 501, and a create of a `hybrid` index on such a fleet is refused.

## Costs, per cluster of 400 nodes (the fleet is about 25 of these)

Huy's guard (2026-12-02): show requests and CPU together for any state work. All figures are estimates; G4 measures them. Assumed: 4,000 publishes a second a cluster (the fleet's 100,000 from ADR 0900's example), manifests of 5 KB, PUT $0.005 and GET $0.0004 a thousand, cross-zone $0.02 a GB.

| Item | Today (bucket) | `metadata.backend: group` |
|---|---|---|
| Publish (commit register swap) | 4,000 PUT/s + 4,000 GET/s: about $52,000 + $4,100 a month | 4,000 Raft writes/s; 2 other-zone copies of 5 KB = 40 MB/s, about $2,100 a month cross-zone; 3 fsyncs each, group-committed |
| Lease renewals | 3 PUT a node a minute = 20 PUT/s, about $260 a month (`anchor` mode: 0.6 a minute) | 20 Raft writes/s, negligible |
| Lease and members reads | with peer view on (default) about 40% of 6 GET a node a minute, about 16 GET/s | ReadIndex reads at the same counts, a leader round each, no fsync |
| Catalog writes | admin rate, a GET plus a PUT each | admin rate, one Raft write each |
| Idle groups | none | no quiescing: every group heartbeats both followers; at 400 groups and a 100 ms heartbeat, 8,000 small messages a second, under $50 a month but steady CPU on voters |
| Memory | none on nodes | the whole register set on each voter (no range placement): 20 to 40 GB a voter, within `max_groups` 64 x 1 GiB only with split on |
| Total, fleet | about $1.4M a month of S3 requests | about $55,000 a month of cross-zone bytes, plus 3 to 7 state voters a cluster |

The publish row dominates both columns. If G4 finds the per-publish cross-zone bytes too high, the register can carry a manifest digest and the manifest ride the quorum log; that is a follow-up, not part of this decision.

## Slices

- **G1.** Callers onto `StateStore` (generated call-site list across meta, cluster, writer, reader, node); a per-family size inventory; blob backend pinned to today's metered requests.
- **G2a.** `serverless.state.metadata.backend`, formation marker and mismatch refusal, transport secret as a bootstrap value; catalog on `group` (cluster config stays on the bucket; see the amendment).
- **G2b.** Leases, members, peer view on `group` (list-with-values); quorum-loss test.
- **G2c.** Shard heads and commit registers on `group`, gated by G4's publish p99; a booted 3-zone fleet creating, writing, searching and deleting an `ebs` index with an empty bucket, and a zone loss in it.
- **G3.** The `seeds` provider, booted with no Kubernetes and no bucket.
- **G4.** Measurements: publish p99 and register latency on group against the bucket, lease rate, voter memory per GB of registers, cross-zone bytes, idle heartbeat CPU. Runs before G2c.
- **G5.** Range placement on voter subsets and quiescing of idle groups, before a cluster's registers outgrow one voter's memory.
- **G6.** State-role snapshot export and restore; required before `serverless.store: none`.
- **G7.** Long-poll change feed replacing change-stripe polls.

## Consequences

- **Easier:** an `ebs` cluster with no object store once G6 lands; metadata reads and publishes without S3 latency (milliseconds instead of 20 to 60 ms a call); about $1.4M a month of fleet S3 requests replaced by about $55,000 of cross-zone bytes (estimates); the same code on every backend.
- **Harder:** state voters become the most critical nodes, need their own volumes in three zones, and today hold every register in memory; a state quorum loss is a cluster outage that we, not S3, must prevent.
- **Ruled out:** a system index as the authoritative store; gossip without a CAS record as the authority on liveness; mixed backends in one cluster.
- **Invariants:** fencing by conditional writes holds; Raft leadership decides nothing about shard ownership; hybrid request budgets are unchanged; no new env knob beyond bootstrap values.

## Review

Two independent reviews (2026-12-18), each briefed with the options and the code, both **accept with changes**, agreeing on option A for metadata and leases on the state role with seeds or Kubernetes discovery; no tie-break needed. Both found a system index workable only with Raft underneath, so not worth its takeover stall, stale listings and merge amplification. Changes taken from them: the transport secret bootstrap cycle; mixed backends as a split-brain risk with a refusing marker; scope widened to writer, reader and node; no second seam beside `StateStore`; costs per cluster with publishes included (the first draft left them out and understated both columns); memory restated for voters that hold every range (1 GiB group cap, split off by default, no quiescing); the takeover gate described as it is (`verdict` revokes early) and the gossip rejection restated; peer view on `group`; failure modes, backup as a precondition and migration made explicit; the old G2 split into three; proposed names marked as proposed and bootstrap values called so.

## Amendment: G2a as built (2026-12-18)

Two independent reviews, briefed with the code, agreed on each point; no tie-break.

- **Only the catalog moves in G2a.** Descriptors, names, tombstones and change stripes go to the boot group with `serverless.state.metadata.backend: group` (which needs `serverless.state.backend: group`). Shard heads, head writers, commit registers, bucket manifests and points in time stay in the bucket until G2c.
- **Cluster config stays in the bucket.** A node reads it in `boot/persisted.rs` before its transport exists, to pick its own settings; reading it from the group there would need the group's client before the node knows its settings. It moves when a bootstrap value can name the group before that read.
- **The formation marker is a reserved key inside the bucket's cluster-config register** (`serverless.state.metadata.formed`), not a register of its own and not in the group. The boot read already fetches that register, so the check costs no extra read; the first node of a cluster records its backend with one conditional write, once in the cluster's lifetime, and `blob` nodes record `blob` too. A node whose backend differs from the record refuses to start, naming `serverless.state.metadata.backend`. A `group` node that finds no record first lists one key under the bucket's descriptors prefix and refuses when a catalog is there (a cluster from before the record), since the orphan sweep reading an empty group catalog would take those indices' containers for orphans. `PUT _cluster/settings` refuses the key (a value or null), `GET` does not show it, and a snapshot's global-state restore leaves it alone.
- **No twin in the group yet.** A boot-time group call could block voters before their replicas run, and while every cluster has a bucket, the bucket's record is seen by every node. The twin comes with `serverless.store: none` (G6), when there is no bucket to hold the record.
- **Known gaps:** the Java shell writes the cluster-config register without knowing the key, and whether it keeps the record is not checked; the transport secret is not yet a bootstrap value.

## Amendment: G2b design (2026-12-19)

Two independent reviews, briefed with the code; they agreed on Q1 to Q3 and Q5 and split on the digest (Q4), settled by a third review (2 to 1 for keeping it first).

- **Its own switch.** Leases, the members index and the digest move with a node bootstrap setting `serverless.state.membership.backend: blob|group` (default `blob`), refused unless `serverless.state.metadata.backend: group`. A quorum loss with leases on the group fences every node, a different downside from the catalog's, so it is not folded into the catalog's switch. The cluster records it as a second reserved key in the bucket's cluster-config register, as the catalog's backend is, and a node set otherwise refuses to start: a node on `group` sees no lease of a node on `blob`, takes its shards over and finds no epochs to replay.
- **Voters are never found through leases alone.** Today both the group client and voter-to-voter replica traffic resolve a voter by its lease (`state_role/backend.rs` `transport_link`, `link.rs`). With leases on the group, a quorum loss longer than a lease lifetime, or a cold restart of every node, would leave voters unable to reach each other: a deadlock. So voters carry addresses in the bootstrap list (`1=n1@host:port`, DNS names resolved at connect) or come from the discovery provider (Kubernetes), each confirmed by the transport handshake (`Client::identify`, which learns the process's ephemeral id) before a call is signed to it. The lease view stays a fast path. Leases on the group are refused without an address for every voter. Rejected: keeping voters' leases in the bucket (two homes for one family, and it blocks G6).
- **Every lease reader moves with `Membership`.** `Membership::new(blob)` keeps today's behaviour over `BlobState`; `with_state` moves it. The readers outside `Membership` (the successor's epochs in `writer/predecessors.rs`, boot support and checkpoint, EBS repair) move in the same change: a successor reading epochs from the wrong home skips the replay and loses acknowledged writes. The S3 path is pinned by metered requests by kind and lease reads by reason, `new` against `with_state(BlobState)`.
- **List-with-values is not native on the bucket.** `StateStore` gains a list returning values whose default answers "not served" (as `watch` does), so the bucket never takes a LIST plus N GETs; the group serves it in one ReadIndex, paged by bytes. On the group it replaces the per-lease reads the digest writer and a run-down refresh make today.
- **Digest and peer view unchanged first.** Kept in format, cadence and meaning; the peer view is the lever on leader egress (about 30 MB/s at 400 nodes if every node read every lease from the leader, an estimate). A persisted setting to skip only the digest write (the lowest live id keeps reading the store) may follow, turned on by default only if G4 measures the write as a real share and peer-view refusals do not rise. Rejected for now: dropping the digest before G4.
- **Safety additions.** Boot refuses when the group's election time plus the client deadline is a large share of the renewal period. After a state outage a node's reaper waits one lease period past its own first renewal before revoking others, so a recovery does not turn every expired lease into a takeover. An applied-but-unanswered renewal across a leader change keeps relying on the own-copy check (`nudge::own_copy`).
- **Required tests:** a quorum loss shorter than a lease lifetime (no node fences), one longer (every node stops acknowledging by its expiry; after restore, voters reform with no live leases and every acknowledged write reads back, one writer an epoch); a cold restart of every node; the leader killed mid-renewal; a planted bucket lease that disagrees with the group, ignored by a successor.
- **Slices:** G2b-1 (main): `Membership` and every lease reader over `StateStore`, list-with-values not served by default, the S3 path pinned. G2b-2: voter address book and handshake confirmation for client and replica paths. G2b-3: the switch, its record, the group's list-with-values, the timing refusal and reaper grace. G2b-4: the tests above.


## Amendment: boot order for leases on the group (2026-12-19)

Two independent reviews agreed. With leases on the group, boot as it stands reads the node's own lease, for its earlier write-log epochs, and enrols before the node's own state replica starts. The group's link also finds peers through the membership that would itself live on the group. A single voter, or a cold start of every voter, would wait forever for a quorum that needs its own replica.

- **Order.** The group store is built first, with a late-bound lease view that answers from the listed voter addresses until the membership exists. The membership is then built over it, with no request. The transport binds, and this node's replica starts right after: hooks built later (cost sections, admin, backup, member driver) are set through slots. Only then is the node's own lease read, linearizably and retried until a boot deadline. Past the deadline boot fails and picks no epoch. Enrolment stays where it is, under the same retry.
- **Rejected:** starting with an empty epoch list and reading it later. The epoch is fixed into the committer, the keeper, the takeover term and the dead-log term, so a restart would reuse an epoch and the first renewal would drop unreplayed epochs, losing acknowledged writes. Also rejected: keeping the node's own epochs in a local file or in the bucket. Nodes are stateless, so a file can only be a floor under the group read. A bucket copy gives the lease family two homes.
- **Guard.** Enrolment before the replica used to keep a second process under the same node id, on another host, from running a replica. With the replica first, that guard is gone. A voter whose disk has no marker, in a cluster whose record says leases are on the group, first runs the duplicate check against the group through the other voters. The replica handler may also accept a voter's messages only from the process confirmed at its listed address. (Built: it covers the listed voters' replica messages; a learned member has no listed address and client calls carry no vote, so neither is checked. A taken process is checked again at its address every ten seconds.)
- **Required tests:**
  - one voter booting cold;
  - three voters restarting together;
  - a non-voter with no quorum failing at the deadline without writing a log part;
  - epochs never reused across restarts;
  - a fresh-disk duplicate refused;
  - the `blob` path's metered requests unchanged.

## Amendment: G4 measurements (2026-12-19)

Measured by `crates/node/src/state_role/tests/idle/costs.rs` (docs/specs/metadata-on-state AC-37): one group of three voters in one process over the real signed transport, each on its own directory with fsync, default host settings and clocks; the bucket is the in-process emulator on the S3 profile (GET 20-30 ms, PUT 40-60 ms). A 1 ms hop is a sleep before every call, a stand-in for a round trip between zones. Release build on a 4-core sandbox: every number is provisional and relative.

The first run found a defect: each 5 KiB write sent 116 to 1,030 replica messages and 1.2 to 2.7 MB, because the leader sent an entry again on every answer to an older append while a follower's sync was pending. The leader now treats what it sent as in flight and sends it again only when a follower refuses a gap (docs/specs/ebs-state-role AC-56). The figures below are after that change.

| Register write, 5 KiB | p50 | p99 | Writes a second | CPU a write | Replica traffic a write |
|---|---|---|---|---|---|
| Group, no hop, 1 writer | 1.0 ms | 3.1 ms | 958 | 1.7 ms | 9.1 messages, 10.7 KB |
| Group, no hop, 16 writers | 4.6 ms | 45 ms | 2,460 | 0.94 ms | 9.3 messages, 11.0 KB |
| Group, 1 ms hop, 1 writer | 4.7 ms | 7.0 ms | 210 | 2.7 ms | 9.1 messages, 10.7 KB |
| Group, 1 ms hop, 16 writers | 43 ms | 68 ms | 362 | 2.5 ms | 9.4 messages, 11.0 KB |
| Group, 1 ms hop, 64 writers | 171 ms | 192 ms | 341 | 2.7 ms | 9.9 messages, 11.7 KB |
| Bucket, 1 writer | 52 ms | 60 ms | 20 | 0.55 ms | one PUT |
| Bucket, 64 writers | 50 ms | 60 ms | 1,138 | 0.05 ms | one PUT each |

A 256 B value (a lease) costs the same messages and latency within a few percent, and about 0.9 KB of replica traffic.

- **Publish latency.** A lone write on the group is about a tenth of the bucket's (7 ms against 60 ms at p99 with the hop). One group stops near 350 writes a second with a 1 ms hop: each leader sends to each follower one call at a time, so a group's rate is set by the round trip. At 16 writers a group's p99 (68 ms) is near the bucket's. The ADR's 4,000 publishes a second a cluster need commit registers spread over a dozen groups or more, which range placement (G5) gives; G2c keeps shard heads and commit registers in ranges, and sending more than one call at a time to a follower is a follow-up if one range runs hot.
- **Cross-zone bytes.** About 2.1 times the value a write (two followers, plus about 350 B of framing), as estimated: 4,000 publishes of 5 KiB a second are about 43 MB/s, plus 5 KiB a write when the writer and the leader sit in different zones.
- **CPU.** About 1 to 2.7 ms of process CPU a write for the client and three replicas together, against 0.05 to 0.55 ms for a bucket write's client: at 4,000 publishes a second, 4 to 11 cores across a cluster's voters. This is the cost the bucket's request bill buys back, and is reported with it as Huy's guard asks.
- **Leases.** 20 renewals a second a cluster are under a tenth of one group's rate.
- **Memory.** The voters held 2.1 bytes each for every byte of registers written (160 MiB of 5 KiB registers), with the log not yet compacted (a snapshot every 100,000 entries): the register set plus its log. The ADR's 20 to 40 GB a voter for every register becomes 40 to 80 GB until a snapshot, which is why range placement (G5) spreads ranges over a pool.
- **Idle.** Measured with quiescing (ADR 0909, docs/specs/ebs-state-role AC-51): 400 idle groups on three nodes used 1.81 cores with quiescing off and 0.33 with it on.

## Amendment: G2c design (2026-12-19)

Two independent reviews, briefed with the code and the G4 numbers; they agreed on Q1 to Q4 and split on how readers notice new commits, settled by a third review (2 to 1 for no watch in this slice).

- **Its own switch.** Shard heads, head writers, commit registers, bucket manifests, points in time, the snapshot taker and restorer, the publisher and the pooled store move with a node bootstrap setting `serverless.state.shards.backend: blob|group` (default `blob`), refused unless `serverless.state.membership.backend: group`. A quorum loss with heads on the group stops every publish and takeover, a different downside again. The cluster records it as a third reserved key, written in the same `set_once_each` as the other two (no extra request); a node set otherwise refuses to start, and an unrecorded cluster's first `group` node refuses when the bucket already holds a shard head (one key listed under `shards/`, once in the cluster's life; every shard that commits holds a head first, and a check for commit registers alone misses a head taken before the first publish). Rejected: folding it into `metadata.backend` (an upgraded G2a node would find empty heads on the group and take shards whose heads are in the bucket: two owners) and a home chosen per index (the keys do not carry the storage mode, and takeover, orphan sweep, pack GC, PITs and snapshots each take one shards home; one wrong route deletes live packs or loses a fence).
- **All indices of such a cluster; `hybrid` is refused there.** Creating or restoring a `hybrid` index is refused with shards on the group, and boot refuses if a `hybrid` descriptor exists; clusters that need `hybrid` indices or the Java shell stay on `blob`. This brings forward the refusal M4 planned for store-free fleets.
- **Throughput first, then load splits.** G4 found one group near 350 writes a second with a 1 ms hop, at 16 and at 64 writers alike, and ranges split only by bytes, so every commit register of a cluster would sit in one range. First, a group's appends to a follower are batched and pipelined (a bounded number of calls in flight, pending entries coalesced into the next call), measured against G4. Then the splitter also splits by write rate, behind a persisted threshold (off until measured, with hysteresis), at the median recently written key; it pays off fully once ranges sit on different voters (G5). A publish that sees `Unavailable` after sending its swap re-reads the register before deciding, as for any ambiguous swap. Rejected: hashing keys over ranges made at formation (keys stay unchanged, M1, and per-index prefix work would scatter over every range).
- **Cluster settings stay in the bucket** until `serverless.store: none` (G6), as the G2a amendment said: they are read before the transport exists and shape the node, and the formation records live in that register.
- **Readers keep being told, not polling.** Readers never poll heads: a writer pushes new commits to readers (`push_link.rs`, `commit_push`), and a new writer announces its open shards (`held_announce.rs`). The register is read once per cold open of a shard, which becomes one linearizable read on the group; tests pin one group read per cold open and none while pushes arrive. A watch over commit registers is not built (it would break at each split and add a held call per reader); G7 may add one as a backstop if pushes are found to be lost.
- **Index splits.** They are disarmed today when shards are held elsewhere (`split_route.rs`), since the halves publish to the bucket. G2c wires the halves through the same registers, or the slice states plainly that `ebs` indices on a `group` cluster do not split yet.
- **Required tests before it is EBS mode's default:** a booted 3-zone fleet with an empty bucket (no request of any kind reaches it) creating, writing, searching, holding a PIT on and deleting an `ebs` index; a zone loss while writing (no acknowledged write lost, one writer an epoch); a quorum loss shorter and longer than a lease lifetime while publishing, with no pack collected during the outage (a failed commit read aborts the sweep, never counts as "unnamed"); a range split forced under publish load and the leader killed mid-swap (no lost or doubled commit generation); a slow group (50 ms injected) not blocking indexing acknowledgements; the formation refusals both ways and the `hybrid` refusals; publish p99 at the target rate with a 1 ms hop, no worse than the bucket's, reported with CPU and cross-zone bytes; voter memory after compaction at a realistic register count; and the `blob` path's metered requests unchanged.
- **Open, decided in the slices:** manifests near the 2 MiB frame (chunking first if any can pass it); snapshot pauses under continuous commit churn (a snapshot every 100,000 entries is about every 25 s at 4,000 publishes a second); no migration of existing clusters (`shards.backend: group` is chosen at formation); losing every voter now loses every shard's commit point, so EBS mode's default waits for the backup (G6).
- **Slices:** G2c-1: batched, pipelined appends to a follower, measured. G2c-2: the switch, its record, the refusals and the homes, with the `blob` path pinned. G2c-3: index split halves on the group. G2c-4: splits by write rate. G2c-5: the fleet, zone-loss, quorum-loss and split tests above.

**G2c-1 as built (2026-12-19).** A peer's sender now carries what queued behind its last call in the next one (up to 64 messages or 1 MiB, docs/specs/ebs-state-role AC-57), so the leader still sends each entry once but a round trip carries many. Measured as in G4 (provisional): with a 1 ms hop, one group rose from 362 to 1,453 writes a second at 16 writers and 1,527 at 64; p99 at 64 writers fell from 192 to 72 ms; CPU a write from about 2.5 to 0.9 ms; replica traffic unchanged at 2.1 times the value. Several calls in flight to one follower were not needed for this step. A p99 near 50 ms at 16 writers with no hop remains unexplained (p50 3.5 ms) and is looked at with the fleet test. A node that does not know batches refuses one whole, so every voter of a group runs the same build; the EBS branch has no released mixed-version upgrade to keep.

**G2c-2 default storage mode (2026-12-19, two independent reviews agreed).** On a cluster with `serverless.state.shards.backend: group`, a create that names no `index.serverless.storage.mode` makes an `ebs` index, with the mode written into its descriptor (readers take a missing key for `hybrid`); `hybrid` named by the request, a template or a restore is refused, naming where it came from. Refusing the default instead would fail every stock client's create and every server-made one (auto-create, data-stream backing indices and rollover, which cannot name a mode). The default is decided in one place that create, data streams, auto-create and restore all pass, after templates are layered and before the copies and shape checks. What `ebs` needs must not fail a create the client cannot fix: a `group` shards node refuses to start without the quorum write log; `serverless.storage.ebs.enabled` cannot be turned off on such a cluster; the shared-bucket join is not wired there (a stock one-shard create would otherwise be refused); a create before the first members read answers retryable 503, not 501. Restores stay refused (501) until a restore onto node disks exists; when it does, a captured descriptor with no mode is rewritten to `ebs`. `GET _settings` shows the mode. Built as G2c-2a (switch, record, homes, start refusals) and G2c-2b (the create default and the refusals above).

**G2c-3 decided (2026-12-19): no index splits on a `group` shards cluster yet.** Every index there is `ebs` (G2c-2), and an `ebs` unit never splits on any cluster: the trigger skips it (`writer/split/trigger.rs`) and a split asked of one is refused (`NO_EBS_SPLIT`, its units log to the quorum write log). Wiring the halves through the group registers would therefore arm nothing. The split route stays unmounted on such a node (`split_route.rs`), with its warning at start. Splitting `ebs` units, on either backend, is its own piece of work: the halves would need the quorum log and node-disk copies moved with them. G2c-4 (splits of state ranges by write rate) is unaffected: it splits the group's key ranges, not indices.

**Formation records across binaries (2026-12-19, from the TLA+ model of formation in PR 2099, not yet merged).** As first built, a binary that did not know a family's record ignored it: a G2a node joined a cluster a G2b node had recorded with leases on the group and kept its own leases in the bucket (two homes), and a newer node meeting an older record wrote its own value for the key the older binary never wrote. Now a record missing beside an earlier one reads, and is written, as `blob` (the binary that wrote the earlier record kept that family in the bucket), also when the earlier record is learnt from a lost write; and the catalog's record names each later family kept on the group (`group+members`, `group+members+shards`), so a binary that compares only the catalog's record refuses instead of splitting a family, and a binary meeting a record that names a family it does not know refuses too. The model checks both rules together (`formation-fixed`); either alone leaves a violation. The bucket is asked only when the register holds no record at all. Records written by earlier builds of this branch read as another version's and must be formed again; the branch has no released cluster to keep.

**Orphan registers and heads on the group (2026-12-19, two independent reviews agreed).** The TLA+ model (PR 2099) found that on a `group` shards cluster a deleted index's commit register can stay on the group for good (a delete that stops before its purge, or a writer whose cache missed the delete creating the register again after the reclaim), since the orphan sweep lists only the bucket; and that a head a late writer takes for a dead incarnation stays until the name is created again. Decided: a separate group walk (`orphans/group.rs`) sharing the container sweep's name parsing, pins and config, run from the same orphan timer thread after it, with its own persisted setting `serverless.janitor.orphan_register_slice_budget` (0, off, until its group cost is measured; sharing the container sweep's budget would also turn on that sweep's bucket LISTs, which find nothing on such a cluster and are skipped there). Its cursor is its own register on the group (`gc/orphan-register-cursor`, never the bucket cursor the Java shell shares); an empty walk with an empty cursor writes nothing. It walks commit registers (`segments/<index>#<uuid>#<shard>/manifest` only) and then heads (`shards/`, templates and bucket members skipped) reads every head of a page before any descriptor (a head is keyed by name, so a descriptor read before it could miss an incarnation created since), and removes, each conditionally on the generation it read, a register whose incarnation the descriptor (read after the listing; an unreadable one fails the slice) no longer names and no pin holds, and a head that names a uuid the descriptor does not and is unowned or expired for longer than a grace (an hour). A head naming no uuid stays. Heads in the bucket are not walked: telling their incarnation takes a GET a head, and a stale one is taken at the next term when the name returns. Left open: an `ebs` incarnation's segment files on node disks are the holders' own GC's (`node_gc.rs`).
