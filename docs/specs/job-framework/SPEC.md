# Job framework, slice 1: one loop and a bounded fair pool under alerting and anomaly detection

## Serves

[ADR 0103](../../adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md), adoption slice 1. Alerting's scheduler keeps its registry, claims, placement and request counts; the thread that drives it and the way due work runs change. Anomaly detection and ISM are `set` kinds (one marker, one owner by rendezvous). AD joins in slice 1c through `Runner::is_due`, which asks the runner's own due checks without a request; ISM joins in slice 1d. [ADR 0103](../../adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md) said AD reads the tenant shards; it does not (amendment there).

## Change

- `oss-meta::jobs` (new module, no node dependency): `JobKind`, the trait a scheduler implements, split into `refresh(now, live)` (reads, as today's refresh), `due(now) -> Vec<Due>` (arithmetic over cached state, no request) and `run(Due)` (the claim and the work). `Due` names tenant, job id and slot.
- `oss-node::jobs`: one loop thread per node that calls `refresh` and `due` for every registered kind, queues the due items by tenant, and runs them on a fixed worker pool (default 8 workers, 2 running per tenant, 64 waiting per node; settings under `serverless.jobs.*`). A due item that finds the queue full is **not claimed**, is counted in the kind's `skipped_slots`, and is left for the second claimer.
- Alerting's `Scheduler::tick` becomes `collect` + `execute` (`tick` stays as the two in sequence, for tests); `boot/alerting_loop.rs` registers it with the shared loop when `OSS_JOBS` is on and keeps the serial loop when off.
- Not changed: registry bytes, claim protocol, `claimers = 2`, placement (`tenant`), refresh TTLs, slot arithmetic, request counts, ISM.

## Acceptance criteria

- AC-1: the requests alerting makes (counted by the meter) in every existing scheduler test equal the numbers they pin today; those tests pass unchanged (`tick` is `collect` then `execute`).
- AC-2: a due item makes no claim request while it waits: the claim is made by the worker that runs it, so an item queued behind busy workers has cost nothing.
- AC-3: no tenant has more than 2 items running at once, and a tenant with 100 due items does not delay another tenant's one due item past the first free worker (round-robin across tenants).
- AC-4: a full waiting queue (64) skips further due items and counts them; memory held by queued items is reserved before it is queued and the reservation fails closed.
- AC-5: a panicking run frees its worker and tenant slot (drop guard) and is reported as failed; the next slot runs.
- AC-6: an idle node (no registered tenant) makes the requests it makes today (the in-use marker read at each refresh) and no more; a tick with nothing due makes none.
- AC-7: with `serverless.jobs.enabled=false` the old per-plugin loops run, so both modes are tested.
- AC-8: stop joins the pool and calls each kind's `close` after the workers finish.
- AC-9: a slot that is listed is not listed again while it waits or runs; a slot the queue refused is released and listed again; listing makes no claim request (a test over the alerting scheduler).

## Test plan

AC-2 to AC-5 and AC-8 are unit tests of the loop with a fake kind and a gate (written first, observed red). AC-1 and AC-6 are the existing alerting and AD scheduler and request-cost suites, run unchanged. AC-7 runs the same suites with the setting off.

## S3 request budget

Unchanged: refresh, claim and run requests are the schedulers' own; the loop adds none. A skipped item removes a claim request, never adds one.

## Switch

`serverless.jobs.enabled` (`OSS_JOBS`), default on, with `OSS_JOBS_WORKERS` 8, `OSS_JOBS_PER_TENANT` 2, `OSS_JOBS_QUEUE` 64; ADR 0103 section 6 (the first slice changes no request and no result; a run that was serial per node becomes parallel up to the pool, which is the measured benefit to confirm: a slow monitor no longer delays the others).

## Risks

Parallel runs of one tenant's monitors race on shared services (`AlertingService`): the per-tenant cap of 2 and the service's own locks bound it; a test runs two at once. A refactor of a 300-line tick can drop a branch (cron, backup grace): the existing cron and backup tests pin them.

## Slice 1c: anomaly detection

AD's scheduler splits the same way (`collect` lists owned detectors that `Runner::is_due`, `execute` calls `Runner::run`), its loop queues onto the same shared pool under the one tenant `_default_` (so at most 2 detectors run at once per node by default, against one before), and its graceful-stop checkpoint flush is the kind's `close`. AC-1 to AC-9 hold for it with the AD scheduler tests; AC-9 for AD is `is_due` (no request, false once the slot is run).

## Slice 1d: index state management

ISM's scheduler splits the same way (`collect` lists owned managed indices whose `next_eval` is due and not held or in flight; `execute` claims and evaluates, re-reading the record as before), with the one tenant `_default_`; on a failed claim `tick` still stops at the first error and releases what it had listed. Its refresh stays at 60 s on the managed-set marker. AC-1 to AC-9 hold with the ISM scheduler tests; AC-9 for ISM is the new `a_listed_index_is_not_listed_again_and_claims_only_when_it_runs`.

## Slice 4a: scheduled runs are node tasks

Serves ADR 0103 section 1. Each run a `Driver` queues registers with the node's task registry (`RunTasks`, implemented by the by-query `Tasks`) as `cluster:scheduled/<kind>` when it is queued, and ends when the run ends. `GET /_tasks` lists it (`actions=cluster:scheduled/*` filters), `POST /_tasks/{id}/_cancel` sets its flag. A run cancelled while queued is not executed, not claimed, and its slot is not listed again by this node (its in-flight mark stays; the next slot is listed as usual); a run that already started is not interrupted. Scheduled runs are counted apart from the 32 by-query tasks (at most 1,024 registered, 1 KiB each from the request-body pool), keep no result and are not kept after they end. A refused registration skips the run like a full queue.

- AC-10: a scheduled run is listed, cancellable and ends with no kept entry, and does not count against the 32 running by-query tasks (`a_scheduled_run_is_listed_cancellable_uncounted_and_leaves_nothing`).
- AC-11: a driver with tasks registers a run, ends it, does not execute a run cancelled while queued, and skips (releasing) a run whose registration is refused (three `kind_tests`).
- Request budget: unchanged (no request). Switch: none; the node-level addition has no downside to measure (ADR 0103 section 6).

## Slice 3: datasource refresh (ip2geo)

The hourly refresh tick becomes a kind on the shared loop. `collect` lists the datasources at most once a period (`OSS_GEOSPATIAL_REFRESH_TICK_SECS`, default 3,600 s; the first pass only starts the clock), making the same reads the ticker made: one of the schedule and one of each definition. `execute` claims the slot with `Schedule::due` (one compare-and-swap) and, on a win, refreshes on the worker instead of on a thread of its own. A node's ticker thread stands down once the kind has adopted the tick; with `OSS_JOBS=false` nothing adopts it and the old ticker runs. The tenant is `_default_`. A refused item is listed again at the next period, still inside its slot, so `release` clears nothing.

- AC-12: the kind lists once a period (none before the first period, none inside it), adopts the tick from the ticker, and of two nodes listing the same datasource at a slot exactly one runs the refresh (`the_kind_lists_once_a_period_and_a_slot_is_won_by_one_node`). The existing tick tests hold unchanged.
- S3 cost: unchanged. Per node per period one read of the schedule register and one per datasource, and one compare-and-swap per datasource per listed pass; an idle minute makes none.

## Slice 4b: the cluster-wide task listing

`GET /_tasks?nodes=_all` answers with this node's running tasks and every peer's, read from the leases the node already holds (no request to the store). The call is the existing task call with task number 0 meaning "list", carrying the `actions` filter (sent only for number 0, so the bytes of a read or cancel are unchanged); each peer answers its own `running_json`. A node asks at most 32 peers at once, waits at most 3 s for each, and stops asking after 10 s overall; a peer that did not answer, answered with a status other than 200, or sent a body that is not a listing is named in `node_failures` with its reason, and the rest are still returned. Without `nodes=_all` the listing is this node's, as before.

- AC-13: the wire request for a listing carries its filter and a read of one task is the same two bytes as before (`a_listing_request_carries_its_action_filter_and_a_task_request_does_not`); the merged body holds every answering node and names each silent, refusing or unreadable peer, and with no peers it is this node's body unchanged (two `tasks_all` tests).
- S3 cost: none. Per listing one transport call to each peer, bounded 32 at a time; an idle cluster makes none.

## Slice 2a: the revision register

A registry can keep a sibling register per shard, `<namespace>/registry/<n>.rev`, one `<tenant> <counter>` line per tenant (counter a 32-bit decimal that wraps, at most ten digits), with the shard's 4,096-entry bound and a byte bound of `MAX_REGISTRY_ENTRIES x (MAX_TENANT_ID_BYTES + 12)`. A registry built `with_revs()` bumps the tenant's counter by compare-and-swap before it swaps the tenant's shard, on a registration, on a removal that will swap, and on `touch` (a change the shard does not show, to a tenant its shard names: it bumps, then rewrites the shard unchanged so its generation moves; a tenant no shard names is left alone). The shard says who exists: a removal drops the tenant's counter after its shard swap (best effort), a tenant counted anew starts at a value derived from the clock so a pruned tenant that returns does not repeat a counter a reader kept, and a register at its bound first drops the counters of tenants its shard no longer names. `revs(shard)` reads the counters and their generation. The shard register's bytes do not change, so a build without this register parses the shard as before. Counters are off unless a registry asks for them; no scheduler reads them in this slice (slice 2b).

- AC-14: the register parses what it writes (ids may hold spaces: the counter is split off at the last space), keeps ids in byte order, wraps at 32 bits, refuses a missing newline, a missing or empty or zero-led or non-numeric or oversized counter, ids out of order or repeated, an invalid id, non-UTF-8 and past-bound input; its key sits beside the shard's and the shard's bytes are unchanged (six `registry_rev` format tests).
- AC-15: each kind of change moves the tenant's counter and a registry without `with_revs` writes none; a shard whose generation moved has a counter that moved with it; `touch` of a tenant no shard names adds it to none (the `registry_revs` meta tests: a counter moves on each kind of change and is pruned with its tenant; touching a tenant no shard names counts nothing; churning past the bound and a register full of dead counters both leave room). The bump-before-swap order is by construction in `register`, `unregister_unless` and `touch` and is not yet interleaved by a test; slice 2b adds the interleaving test with the reader.
- S3 cost: with counters on, a registration or a touch adds one read and one compare-and-swap of the counter register (held by `counters_add_one_read_and_one_write_to_a_change_and_none_when_off`), and a removal adds that plus one read and one swap to prune. None when off. No run, idle minute or visit adds any.

## Slice 2b: alerting re-reads only changed tenants

With `OSS_REGISTRY_REVS` on (default off, as ADR 0103 keeps today's defaults), the alerting refresh reads one register per active shard for its generation. A shard whose generation is unchanged costs nothing more; a shard that moved has its `.rev` register read and only tenants whose counter changed are re-read. Every 12th refresh re-reads everything, and a tenant with no counter is always re-read.

- AC-16: a refresh re-reads only the tenants whose counter moved, a registry without counters is read in full each refresh, and a tenant with no counter is read whatever the shard says (the `rev_cache` unit tests, including the request counts).
- S3 cost: an idle cluster reads one register per active shard per refresh (as before) and no tenant index; a change adds one `.rev` read. CPU: one map compare per tenant of a moved shard.

## Slice 5a: the `schedule` capability's contract

A plugin that declares `schedules` in its manifest (up to 4 kinds: `kind`, `discovery` `tenant` or `shard`, `min_interval_s` 10 to 86,400, `max_jobs_per_tenant` 1 to 1,000), holds the `schedule` capability and serves the `job_run` point registers jobs through three host operations, `schedule.put` (kind, id, period), `schedule.get` and `schedule.delete`, and is called once per slot with `{kind, tenant, id, slot_start_ms, slot_end_ms}`. The plugin gets no thread, timer, registry or claim. Native tier only for now (WASM and library tiers follow on the same bytes). This slice is the contract in `oss-ext`; the node's side (the sink over the registry and a `JobKind` that calls `job_run`) is slice 5b.

- AC-17: the operations and the `job_run` call round-trip as bytes; short, wrong-version, trailing, over-long, non-UTF-8 input, a zero period and a slot that ends no later than it starts are refused; the backend serves the three operations and defers every other to the backend behind it; a sink's refusal and bad bytes are the host's errors (`tests/schedule.rs`); the capability opens exactly its three operations (`tests/host.rs`).
- AC-18: a manifest's schedules are read with their bounds and `discovery` defaults to `tenant`; `schedules`, the `job_run` point and the `schedule` capability each need the other two; bounds, names, a repeated kind, an unknown key and a fifth kind are refused with the key at fault; a WASM or gRPC plugin may not hold it (`tests/manifest_schedules.rs`).
- S3 cost: none (a contract; no request). The cost of a registered job is the registry's, stated with slice 5b.

## Slice 5b-1: where a plugin's jobs are kept

A plugin kind's jobs live in `<namespace>/jobs/<tenant>`, one register a tenant of `<id> <period>` lines in byte order (at most 1,000 jobs, ids of at most 128 bytes that are also valid claim names), beside the namespace's schedule registry (`PluginJobStore` in `oss-meta`). A put writes the job set and then registers the tenant; the last delete removes the tenant from the registry unless a job came back; a claim is the registry's, per job and slot.

- AC-19: the register parses what it writes, keeps ids in byte order, refuses damage, out-of-range periods and a job past the bound, and derives its key from the namespace and tenant (`tests/plugin_jobs.rs` in `oss-format`); a job is put, read, replaced and deleted on all three backends; the tenant is in the registry exactly while it holds a job; a kind holds no more jobs than its limit and a replacement is not one more; a bad id is refused before any write; a damaged register is an error and never an empty set; a claim is per job and per slot (the `plugin_jobs` meta tests).
- S3 cost: a put that changes nothing is one read; a change is two reads and two writes (the job register and the registry's shard), the same as a monitor put, and a kind's first job adds the in-use marker (one read, one create); a delete that leaves jobs is one read and one write, and the last one adds the registry's read and swap. A read of a tenant's jobs is one GET. Nothing is listed and an idle plugin makes no request.

## Slice 5b-2: the node runs a plugin's jobs

`PluginSchedules` serves `schedule.put/get/delete` for a plugin's declared kinds over the slice 5b-1 store (a call with no tenant, an undeclared kind, a period under the kind's `min_interval_s`, an id past 128 bytes or one that is not a path segment is `Invalid`; a tenant at the kind's `max_jobs_per_tenant` is `Budget`). `PluginJobKind` is a `JobKind` for one plugin's one kind on the shared job pool: it lists at half the kind's shortest period (at least every 5 s), reads the marker (one GET; an unused kind stops there), then the shards, then one register a tenant, and queues each job whose slot moved since this node last saw it; a worker claims the slot (one compare-and-swap) and calls `job_run`. The first sight of a job only remembers its slot. A scheduled run is a node task like the others.

- AC-20: a plugin registers, reads, replaces and deletes its own job and no other tenant's (`schedule_tests`); a call is held to what the manifest declared, including the kind's job limit (`schedule_tests`); a plugin registers a job through the host it was given, grant and backend chain in the path (`a_plugin_registers_a_job_through_the_host_it_was_given`); a job runs once for each slot after the one it was first seen in, a second node loses the claim and calls nothing, and the next slot runs again; a job the queue refused is listed again and a deleted one is not; an idle kind makes at most one read.
- S3 cost: registering is the 5b-1 cost. A node lists every kind it hosts at half the kind's shortest period: one marker GET when unused; otherwise the bitmap or shard reads plus one GET a tenant that holds jobs, on every node (tenant discovery; `shard` placement, which cuts this by the node count, is slice 6). A run is one claim compare-and-swap, made by every node that lists the slot and won by one. CPU: one parse of at most 135 KiB a tenant a listing.

## Slice 6: `shard` placement, measured

A plugin kind whose manifest declares `"discovery": "shard"` reads only the registry shards it is one of the two highest-rendezvous-weight live nodes for (`job_loop::placement`, the same hash shard placement uses, keyed by the kind's namespace and the shard number), instead of every active shard. Every node computes the answer from the live list alone; a node with no live list reads all shards; a wrong answer for one refresh costs a skipped or duplicate read, never a duplicate run, because the claim still decides. `tenant` discovery (the default) is unchanged. It stays a per-kind declaration; a cluster setting for alerting and anomaly detection is a later change that reuses the same function.

- AC-21: a shard is tried by the `claimers` highest-weighted distinct live nodes, best first (one claimer's pick is the two's first); another namespace places a shard elsewhere; a node leaving moves only the shards it held; a `shard` kind lists a strict subset of the tenants on one node and every tenant on some node, and with no live list reads everything (`job_loop::placement_tests`, `schedule_tests`).
- Measured (provisional: arithmetic over the placement hash, no store), 256 shards, two claimers, node ids `node-000..`: N = 16, mean 32 shards a node, busiest 42 (skew 1.31), no idle node; N = 64, mean 8, busiest 18 (skew 2.25), 1 node reads none; N = 128, mean 4, busiest 9 (skew 2.25), 4 nodes read none. The tests hold the skew at 1.35, 2.3 and 2.3. Registry shard reads a node makes a listing: all active shards in `tenant` (up to 256) against about 512 / N in `shard` (32, 8 and 4 on average, 42, 18 and 9 at most).
- Promotion: the spread is bounded and the busiest node reads at most 9 to 42 shards against up to 256, so the mode is sound; it is not made the default, as ADR 0103 says, until it has run on a multi-node cluster and `serverless.jobs.placement` exists for alerting and anomaly detection.

## Slice 7: the placement and claimer settings

`serverless.jobs.placement` (`manifest` default, `tenant`, `shard`) and `serverless.jobs.claimers` (1 to 4, default 2) are cluster settings read once at node start, with no environment layer (`OSS_JOBS_PLACEMENT` and `OSS_JOBS_CLAIMERS` are ignored and named, as for every moved knob). `manifest` keeps each plugin kind's declared discovery, so the default changes no behaviour and no request. `tenant` and `shard` override every plugin kind. One claimer lists each shard once, halving the listing cost against two; if that node leaves the fleet's view, the node that takes the shard over has never seen its jobs, so its first listing only remembers their slot and that slot's run is skipped (one period of each job on the shard, not a delay); the next slot runs. Two claimers keep a second node holding the marks, so no slot is skipped. Two claimers keep a gap-free listing through one node's loss. Alerting and anomaly detection keep their own discovery; they take the setting in a later slice.

- AC-22: the register's value reaches the node's switches, defaults to `manifest` and 2, and a refused value takes the default (`boot::persisted_tests`); the policy overrides a kind's declared discovery either way, `manifest` keeps it, one claimer lists each tenant once across sixteen nodes and two list it twice, a count of 0 is held at 1 (`schedule_tests`); sixteen nodes sharing one store in `shard` placement run every one of sixty jobs exactly once per slot with two claimers, with one, and with a node missing from the fleet's view, whose shards the live list hands to the others (`a_fleet_in_shard_placement_runs_every_job_once_per_slot`, one process, one emulator store, so provisional).
- S3 cost: none added at the default. `shard` with two claimers is slice 6's measured cost; one claimer halves it again. CPU: one rendezvous hash a shard a listing.
- A takeover skips exactly one slot with one claimer and none with two (`a_takeover_skips_one_slot_with_one_claimer_and_none_with_two`).
- Not done: a run of separate node processes; the in-process fleet test is the multi-node evidence and says so.

## Slice 8: async search jobs are node tasks

Each running asynchronous search job (the node's routes and the plugins' `job.submit` alike) registers in the task registry as `cluster:search/job` when it starts and ends with its thread, so `GET /_tasks` lists it (`actions=cluster:search/job` filters) and `POST /_tasks/{id}/_cancel` stops it at its next shard. The task's cancel flag is the job's own: a cancel through either door reaches the other, and the job reads `task_cancelled`. The job registry is not folded into the task registry: kept results, tenant and user ownership, the 8 running, 2 per tenant, 64 kept and 32 MiB of ADR 0084 stay with the jobs, and the task is a view of a running job only, so a finished result is not a task. The caps re-derived: job tasks count against the scheduled-run bound (1,024 entries of 1 KiB from the request-body pool, apart from the 32 by-query tasks), at most 8 running jobs a registry and two registries a node make 16 of them and 16 KiB, so the by-query bounds of ADR 0072 and the job bounds of ADR 0084 do not move. A node whose task registry is full or whose pool cannot hold the entry runs the job without a task. Parent and child tasks stay out: a search job has no child task to name.

- AC-23: a running job is a `cluster:search/job` task whose description names its id and which ends with the job; a task cancel stops the job and it reads `task_cancelled`; the API's delete sets the same flag; a registry that refuses a task still runs the job (`jobs::tests`, three tests) and a real task registry lists it apart from by-query tasks and stops it (`an_async_search_job_is_listed_as_a_search_task_and_a_task_cancel_stops_it`).
- Limits and ownership: a job's task counts against the same 1,024 scheduled-run entries, and a refused entry leaves the job running without a task. A search job of the async search routes belongs to the user who submitted it: `/_tasks` (list, `nodes=_all`, get and cancel) shows and cancels it only for that user, anyone else gets an empty listing or a 404 identical to a missing task. A call to another node names the user on the task request (`viewer`, written after the other fields; a call from an older node ends before it and reads as none, which sees no owned task), and the node trusts it because the peer link is signed. A by-query task (`_delete_by_query`, `_update_by_query`, `_reindex` with `wait_for_completion=false`) belongs to its submitter the same way, running and kept (`a_by_query_task_is_its_submitters_while_running_and_when_finished`). A job a plugin submits and scheduled runs stay unowned, so any caller of `/_tasks` still sees them: they have no submitting user. There is no administrator override. A task cancel stops the job at its next shard and is not counted in the async search `cancelled` stat, which counts deletes (`a_running_search_is_a_task_of_its_submitter_only`, `an_owned_task_is_listed_read_and_cancelled_only_for_its_owner`, `a_peer_call_reaches_an_owned_task_only_as_its_owner`, `a_listing_of_every_node_shows_the_viewers_tasks_only`, `the_viewer_travels_and_a_call_without_one_reads_as_none`).
- S3 cost: none (memory only). CPU: one registry insert and remove a job.

## Slice 9: alerting takes the placement setting

Alerting is the one native kind that reads the 256 tenant shards (anomaly detection and ISM read one marker), so it is the one the `serverless.jobs.placement` and `serverless.jobs.claimers` settings change. `manifest` (the default) and `tenant` keep today's rule: every node reads every active shard, and a monitor is tried by the `claimers` live nodes with the highest rendezvous weight for its `tenant/monitor` name (2 by default). `shard` places each registry shard, under the namespace `alerting`, on its `claimers` highest-weighted live nodes: only they read it, and they try the monitors of its tenants, best first, the first as the primary and the others as backups that wait the backup grace and read the claim before they write it. The claim register still decides a slot, so a run is at most once whichever placement a node has. A node that knows no live list reads every shard.

- AC-24: the default placement is the old two-node rule for every monitor name and node set; in `shard` placement exactly `claimers` live nodes read each of the 256 shards and try its monitors in the shard's rank order, any other node does neither, one node is every claimer, and a node with no live list reads every shard (`alerting_run::placement::tests`); across six nodes the standing reads of a refresh fall to about a third while the monitor still runs exactly once a slot on a claimer (`shard_placement_has_only_the_shards_claimers_read_the_registry_and_run_the_slot_once`).
- S3 cost: `tenant` and `manifest` add none. `shard`: a node's refresh reads `claimers x 256 / N` shards instead of every active shard (measured here, 6 nodes, 2 claimers, one monitor: 1,550 requests for the fleet's refresh in tenant placement and 522 in shard placement, the emulator's counts, provisional). The claim costs are unchanged. The 12th-visit repair scan reads only the shards the node keeps. CPU: in `shard`, `claimers x N` hashes for each of the 256 shards to decide what a node reads and once more for each shard that holds a monitor (about 5 million hashes at 10,000 nodes, once a refresh); in `tenant`, a list of at most `claimers` ids a monitor.
- Cost of the mode, as ADR 0103 says: it is coarse (a shard's tenants share its claimers, so a hot shard runs on two nodes), it stays opt-in, and a change of the live set moves about `claimers x 256 / N` shards, whose tenants a new claimer reads in full (a regained shard is never trusted from its old counters) and whose due slot it may claim at once; the claim register keeps the slot to one run.
- Not done: a run of separate node processes; the 6-node test is in one process. The boot wiring is a `policy` function whose mapping is tested; the call that hands it to the scheduler is not.


## Slice 10: one user's share of the by-query slots

A node runs at most 32 by-query and reindex tasks, and with millions of tenants one user submitting slowly finishing requests could hold all of them. `serverless.tasks.per_owner.max` (persisted cluster setting, read at node start; 1 to 32, default 8) caps the running by-query tasks one user holds on a node; a further one answers 429 `es_rejected_execution_exception` ("this user already has too many tasks running on this node"), and finishing a task frees a place. The user is the request principal, the same name that owns the task. An empty principal (security off: every caller is the same) and a task nobody owns are bounded by the node's 32 only, and scheduled runs and search jobs were never part of the 32, so the cap does not touch them.

- AC-25: a user over the cap is refused with 429 while another user, an unowned task and an empty owner still start, and a finish frees a place (`limit_tests`, two tests); the setting is read from the register with 8 when absent or out of range (`persisted_tests`).
- Default 8, on: the downside is a user who legitimately runs more than 8 by-query tasks on one node at once now sees 429 and retries or raises the setting (32 is the old behaviour). The cap exists because four users could fill a node before; no S3 request and no extra memory (a count over at most 32 entries under the lock the start already takes).
- Not done: an administrator override of task ownership. The tasks module sees only the principal's name, not roles, so an override needs the security view's role lookup on every task call, a read of security documents the task routes do not make today; left until it is wanted. The cap is per node, not per cluster, and per user name, not per tenant: the name carries no tenant, so two users of one tenant each get a share.
