# 0103: One job framework: scheduled runs are node tasks, claimed through the schedule registry

**Status:** Accepted after independent review, 2026-12-02 (three rounds: the first found six blocking points, the second one, the third one ordering fix; all folded in. No core requirement was found broken at any round: no LIST, no lock or leader, memory reserved, requests flat in tenants and indexes.)

## Context

OpenSearch has two task systems. The **Task Management API** (`/_tasks`, cancel, parent and child tasks, resource stats) lives in node memory and is coordinated by the node that received the request. **Persistent tasks** and the **Job Scheduler plugin** keep durable state in the cluster state or in a system index, and a cluster manager assigns each task to a node. Alerting, anomaly detection, ISM and ip2geo all depend on the second.

What this repository has today:

- **Node tasks, built.** [ADR 0072](0072-tasks-are-node-local-memory-with-no-blob-requests.md): an in-memory registry in `oss-node` (32 running, 128 kept, 64 KiB reservation each, no blob request, no timer), `GET /_tasks`, `GET /_tasks/{id}`, `_cancel`, and a relay of an id to its node over `internal:serverless/tasks/call`. [ADR 0084](0084-asynchronous-search-is-a-native-plugin-over-node-local-jobs.md) adds a second registry for search jobs, in its own namespace.
- **A shared schedule registry, built.** `ScheduleRegistry` (`oss-meta`, 256 shard registers, a per-monitor run-claim register, an active-shard bitmap, #1279), namespaced per plugin: alerting, anomaly detection and ISM each hold one. A claim is one compare-and-swap, at most once per slot.
- **Three loops built on it, each with its own copy of the rest.** `boot/alerting_loop.rs`, `boot/ad_loop.rs`, `boot/ism_loop.rs`, plus `alerting_run/schedule.rs`, `ad_route/schedule.rs` and `ism_run/schedule.rs` (about 800 lines). Each has its own tick, refresh and worker threads, and two discovery shapes: alerting and AD read the 256 tenant shards (300 s TTL, top 2 nodes by tenant hash); ISM reads one managed-set marker every 60 s and re-reads only when its version moves, owns an index by rendezvous weight on the index name, and uses `ScheduleRegistry` for claims only. [ADR 0078](0078-anomaly-detection-is-ported-natively.md) and [ADR 0077](0077-index-state-management-is-ported-natively.md) both say a later change merges them.
- **A plugin host with no schedule.** [ADR 0080](0080-one-plugin-system-three-tiers.md) names a `schedule` capability as the missing piece for alerting, ISM and AD to become libraries; section 9 says it must carry the registry and the placement, not only the claim.
- **ip2geo refresh, in progress.** `ip2geo_route.rs` starts a thread on create and has no periodic refresh; `update_interval_in_days` is stored and unused.

The question: do we need a node-level API, a cluster-level framework, or both, and does it scale to the target (10M tenants, about 10 indexes each, hundreds of nodes a cluster, then many clusters; no cluster manager).

## Decision

**Both, at different layers, with one join: a scheduled run is a node task.**

### 1. Node level: keep ADR 0072, add four things, still no blob request

- **Scheduled runs and search jobs register as tasks** in the one registry (action `cluster:scheduled/<kind>`, `cluster:search/job`), so `/_tasks` lists and cancels them. ADR 0084's separate namespace is folded in by its own slice; the id format and the transport relay do not change.
- **Parent and child.** A task may name a parent id on the same node; cancelling the parent sets the children's flags (in process). A child on another node is not tracked: a forwarded request carries the parent's deadline, and a cancel reaches it best-effort over the transport action `internal:serverless/tasks/call`. `parent_task_id` filters the listing.
- **Cancellation hooks.** A task has `cancellable` and a cooperative check the work calls at its natural boundary (a page, a segment, a search stage, a job step); a non-cancellable kind answers 400 as stock does. No thread is killed.
- **Resource tracking.** The task's reservation from its memory pool and its running time are in `detailed=true`, which is arithmetic over the registry and costs nothing.
- **A cluster-wide list**, opt-in with `nodes=_all`: the receiving node fans out over the leases it already holds (no S3 request), at most 32 calls at once, each answer capped at 64 KiB and the whole at 4 MiB, 3 s a node and 10 s overall, and a node that does not answer in time is named in `node_failures`; the default stays this node only. A cancel or read by id is one hop to the node the id names (as today), so it does not scale with the cluster. `group_by=parents` is a fold over what came back. Cost: zero S3 requests; N transport calls for an `_all` listing, an admin operation, not a hot path.

### 2. Cluster level: no persistent-task state, no assigner; a job is a registry entry and a claim

A **job kind** is a trait in a new module `oss-meta::jobs`, with the registry protocols already in `ScheduleRegistry` moved under it:

```
JobKind { name, namespace, discovery, min_interval, due(job, now) -> slot, run(ctx, job, slot) -> Outcome }
```

- **Two discovery shapes, both kept.** `registry` (alerting, AD, a tenant's jobs found through the 256 shard registers) and `set` (ISM: one deployment-wide managed-set marker, re-read only when its version moves, owner by rendezvous on the job id). The framework unifies the loop, claim, queue, fairness, backpressure and task registration; it does not force ISM onto tenant shards, whose cost for per-index jobs would be worse than today's one read per 60 s. Per-tenant job caps apply to `registry` kinds; a `set` kind is bounded by its own fleet cap.
- **Registration, `registry` kinds.** Every mutation of a job (an enabled put, a disabled put, a schedule change, a delete) writes the job, then bumps the tenant's `rev` in a **sibling register**, `registry/<n>.rev`, one `<tenant> <rev>` line per tenant, written by compare-and-swap, and **last always** swaps the tenant's shard entry as today. The order matters: an owner that sees the shard's generation move reads `.rev` after it, so it always sees the bump that came before (a test interleaves an owner's visit between each pair of writes). A mutator that crashes after the bump and before the shard swap leaves the change to the 12th-visit fallback, and its caller got an error. The shard register's bytes do not change, so an older build parses, registers and unregisters exactly as before and never misreads a tenant id (a rev suffix inside the shard line would have been read by an old parser as a different tenant). A mutation is a user operation, so this adds one compare-and-swap per mutation and none per run. The `.rev` register has the shard's 4,096-entry bound and its own byte bound (`MAX_REGISTRY_ENTRIES x (MAX_TENANT_ID_BYTES + 12)`); the 1.05 million tenant ceiling is unchanged. An owner reads a shard's `.rev` register only when the shard's own generation moved since its last visit, so a quiet shard costs the one read it costs today (the standing figures below are the idle ones; a shard that moves adds one `.rev` read for the owners that visit it). The format slice adds corrupt-case tests and a test that an old-parser reads the shard bytes a new writer produces unchanged (`crates/format/AGENTS.md`).
- **The change hint is advisory, with a fallback.** An owner keeps the last `rev` it read per tenant and re-reads the tenant's job set only when `rev` moved. An older build does not bump `rev` (and a disable by an old build is seen only by the fallback, so up to 12 TTLs, one hour, late: stated in the spec and `docs/compatibility.md`), so every `REPAIR_EVERY`-th (12th) visit an owner re-reads the sets of its tenants regardless, and does the full shard scan of its owned shards that exists today. The fallback is priced below and is removed (with its price) once a fleet-wide minimum version is recorded; until then a mixed fleet is correct and a little dearer.
- **Placement is a setting with two modes, and the default is today's.** `tenant` (default): a tenant's jobs run on its top 2 nodes by hash, spreading evenly with the tenants and making every node read every active shard. `shard`: the 256 shards are placed by rendezvous on live nodes, the top 2 read the shard and run its tenants' jobs, so a node's reads fall as 2 x 256 / N. `shard` is **opt-in** until measured, because it is coarse: 512 shard slots serve at most 512 nodes, many nodes own none at N = 500, and one shard of 4,096 tenants at 60 s is about 68 runs/s on 2 owners, above one node's pool. It is not safe to turn on past N of about 128 (4 shard slots a node) without the two-level fan below. The trigger for that follow-up ADR (a two-level fan of more shards, a format change) is stated as numbers: standing registry reads above 1 request/s a node, or one shard's due rate above 50% of its owners' worker capacity.
- **Claims.** A claim is one compare-and-swap of `runs/<job>` from a lower slot to this one, hinted with the generation the last claim returned: the winner pays 1 PUT. A second claimer is stale after the winner's claim and pays a failed swap and a read, so `claimers = 2` (today's rule: the top 2 try, which keeps a run if the primary dies inside its lease) costs about 3 requests a run; `claimers = 1` (only the top-ranked live node tries, the second only once membership drops it) costs 1 and can miss a slot for up to a lease TTL after a node dies. **Default 2, today's behaviour,** so slice 1 changes nothing; `claimers = 1` is a setting to turn on when the lost slot is measured against the 2 requests saved. **The claim is taken when a worker is free, not when the slot is due**, so a slot a busy node skips is left for its second owner.
- **Rebalance** needs no coordinator: a change of the live set re-derives ownership (as ISM refreshes today). A join takes about 512 / N shard slots from the others (`shard`) or 2 / N of the tenants (`tenant`); a leave hands them to the next-ranked node. The claim register decides a slot when two nodes briefly disagree: at most one run, never two. A new owner reads once and claims from the next slot; missed slots are not backfilled, as stock job scheduler does not.
- **Fair, bounded, back-pressured execution.** One loop thread per node replaces the three; due jobs are queued by tenant and a worker pool takes them round-robin across tenants. Defaults, each a setting: 8 workers, 2 running per tenant, 64 due-but-waiting per node. A due job that finds the queue full is **skipped here, counted in `skipped_slots`, and not claimed**, so the second owner can still run it; a slot skipped by every owner is a missed slot, shown in the kind's stats, not silently. Per-tenant cap 1,000 jobs, per-kind interval floors (60 s alerting and AD, 5 minutes ISM, 1 day ip2geo), a per-kind fleet cap (default 1,000,000 for `registry` kinds, 100,000 for `set` kinds). Start times spread by hash over the first `min(5 s, interval / 10)` of a slot; a run's window is still the slot's boundaries.
- **Memory is reserved before it is held.** An owner caches each owned job's id, next slot and `rev` (about 64 bytes) and, within a `Jobs` pool budget (default 64 MiB a node, reserved at start), the job body (the kind's body cap, default 64 KiB); a job beyond the budget keeps no body and costs one GET when it runs. So the bound is the pool, not tenants x jobs x body, and a reservation that fails makes the owner skip the job (counted), never exceed the pool.
- **Each run is a node task** (section 1), carries its tenant and is charged to that tenant's request counters.

### 3. Plugin host: the `schedule` capability (ADR 0080 section 9)

A manifest declares `schedules: [{kind, discovery, min_interval_s, max_jobs_per_tenant, budget}]`. The plugin gets `schedule.put/delete/get`, and the host calls its new effectful point `job_run` with `{tenant, id, slot_start, slot_end}` at most once per slot under the call's budget (searches, state operations, egress, default zero each). The plugin never gets a thread, a timer, the registry or the claim. The host table grows (a minor ABI version). Native in-process plugins adopt it first; WASM and library tiers follow on the same contract; gRPC plugins get no capability (ADR 0080).

### 4. Adoption order, each slice with its own spec and existing tests pinning old behaviour

1. Extract `oss-meta::jobs` and one loop and pool under alerting and AD, `tenant` placement, `claimers = 2`: no behaviour or request change (their request-budget tests pin it). ISM keeps its `set` discovery on the same loop.
2. The `.rev` sibling register, with the mutation rule and the fallback (a format slice, shard bytes unchanged, old-parser and corrupt-case tests).
3. ip2geo refresh as the first new kind (the geo thread builds on `ScheduleRegistry` namespace `ip2geo` and the trait meanwhile).
4. Runs and search jobs register as tasks; parent and child; `nodes=_all` (ADR 0084's caps of 8 running and 64 kept are re-derived against ADR 0072's 32 and 128 in that slice's spec before the registries merge).
5. The `schedule` capability in the plugin host.
6. `shard` placement, measured at N = 16, 64 and 128 on the emulator (provisional) and promoted only if skew and runs per node are within bounds.

### 5. Cost model

N nodes, S = 256 shards, A active shards (the bitmap, #1279), TTL = 300 s, T_n tenants a node owns, 2 registry kinds (alerting, AD), each its own namespace, bitmap and shards.

| Standing cost | Today | This ADR, `tenant` (default) | This ADR, `shard` (opt-in) |
|---|---|---|---|
| Registry reads per node per TTL, per kind | 1 + A, plus every 12th visit 256 (the repair scan) | the same: 1 + A, repair every 12th | 1 + 2A / N, repair over owned shards |
| Tenant job sets per node per TTL | T, every registered tenant (alerting reads each tenant's monitor index before it decides whether the node tries it) | only tenants whose `rev` moved; plus T / 12 from the fallback | the same, over 2T / N tenants |
| Cluster, A = 256, N = 500, 2 kinds | 2 x 500 x 257 = 257,000 reads/TTL (857 req/s), the repair scan adds about 71 req/s (2 x 500 x 256 / 12 / 300 s) | the same (the loop is shared, the namespaces are not); the saving is the tenant set reads and ISM staying at 1 read/60 s | 2 x (1 + 500 + 512) = about 2,026 reads/TTL (6.8 req/s) |

The honest reading: `tenant` mode leaves alerting's registry cost as it is (857 req/s of standing reads at 500 nodes with every shard active, already the case) and removes the per-tenant set reads; only `shard` mode changes the slope in N, and it is opt-in until slice 6. Tenants with jobs are bounded by the 1.05 million ceiling per cluster; the target of 10M tenants is several clusters (about 10 at 1M job-holding tenants each) or the two-level fan, not a larger single registry. **The idle cost is flat in tenants and indexes**: it depends on A (at most 256), N and the fallback fraction.

| Per run | Cost |
|---|---|
| Winner's claim | 1 PUT (hinted) |
| `claimers = 2`, loser | 1 failed PUT + 1 GET, unless the winner's claim is seen first; 3 requests a run in all |
| `claimers = 1` | 1 |
| Job body beyond the `Jobs` budget | 1 GET |
| The job's own work | its search or refresh, charged to the tenant |

Load: one million enabled 60 s monitors is 16,667 runs/s, 33 a node at 500 nodes in `tenant` mode (even), each a search and a claim. That is the tenants' bill; the caps bound it, the framework's own cost is the claim.

### 6. Switches (BUILD RULE)

`serverless.jobs.enabled` default on (slice 1 changes nothing). `serverless.jobs.placement` = `tenant` (default) or `shard`; `serverless.jobs.claimers` = 2 (default) or 1; the `rev` change hint is on once its fallback is in. Both modes of each setting have tests in CI; the existing tests pin the old behaviour. The node-level additions add no request and have no downside to measure, so no switch.

## Alternatives rejected

- **A persistent-task store with a cluster manager that assigns tasks** (stock): needs a leader and a durable assignment; no leader, no poll.
- **Per-plugin schedulers, as built**: three copies of the tick, pool and placement; no shared fairness or backpressure.
- **A durable task result store (`.tasks`)**: a PUT per task for a result read once or never; ADR 0072 and 0084 decided that and this keeps it.
- **A job lease or timer per job**: a request per job per interval.
- **One registry-wide `rev` register**: serialises every mutation of every tenant on one compare-and-swap.

## Consequences

- Easier: one place for the register, claim, placement, fairness, backpressure and memory rules; a new kind (ip2geo) is a `JobKind` of about 100 lines; every scheduled run is visible and cancellable in `/_tasks`; the plugin `schedule` capability has a host side to lift.
- Harder: slices 1 and 3 of the adoption move working code under three plugins' tests; `rev` is a new sibling register with a fallback that costs T / 12 reads per TTL until a minimum version is recorded; `shard` placement is coarse and stays opt-in; scaling one registry past about 1.05 million job-holding tenants or about 128 nodes in `shard` mode needs the two-level fan, its own ADR.
- Rules out: a durable task result, a cluster-manager assigner, a plugin-owned timer, and exactly-once execution (at most once per slot).

## Amendment, 2026-12-02: which plugins read the tenant shards

Built code shows only **alerting** reads the 256 tenant shards. Anomaly detection reads one detector-set marker, takes the single owner by rendezvous on the detector name, and its runner decides due itself; ISM reads one managed-set marker. Both are `set` kinds, not `registry` kinds, so the standing-read table (which counted two `registry` kinds) is for alerting alone: halve its "today" and "this ADR" rows (500 nodes, every shard active: 128,500 reads per TTL, 428 req/s, and the repair scan about 36 req/s). Nothing else in the decision changes; slice 1 is alerting, and AD and ISM join the loop in slice 3 as `set` kinds. The change hint of slice 2 is now also served by `crates/node/src/meta_hint.rs` (the idle-S3 work, [spec](../specs/meta-change-hint/SPEC.md)): slice 2 reuses its epoch to say that a tenant's set moved before it adds a `.rev` register.
