# Job framework, slice 1: one loop and a bounded fair pool under alerting and anomaly detection

## Serves

[ADR 0103](../../adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md), adoption slice 1. Alerting's and AD's schedulers keep their registry, claims, placement and request counts; the thread that drives them and the way due work runs change. ISM keeps its own loop in this slice (its `set` discovery moves onto the shared loop in slice 3 of the adoption list).

## Change

- `oss-meta::jobs` (new module, no node dependency): `JobKind`, the trait a scheduler implements, split into `refresh(now, live)` (reads, as today's refresh), `due(now) -> Vec<Due>` (arithmetic over cached state, no request) and `run(Due)` (the claim and the work). `Due` names tenant, job id and slot.
- `oss-node::jobs`: one loop thread per node that calls `refresh` and `due` for every registered kind, queues the due items by tenant, and runs them on a fixed worker pool (default 8 workers, 2 running per tenant, 64 waiting per node; settings under `serverless.jobs.*`). A due item that finds the queue full is **not claimed**, is counted in the kind's `skipped_slots`, and is left for the second claimer.
- Alerting's `Scheduler::tick` and AD's become `refresh` + `due` + `run`; the loops `boot/alerting_loop.rs` and `boot/ad_loop.rs` are replaced by registering the two kinds with the shared loop. AD's graceful-stop checkpoint flush stays as the kind's `close`.
- Not changed: registry bytes, claim protocol, `claimers = 2`, placement (`tenant`), refresh TTLs, slot arithmetic, request counts, ISM.

## Acceptance criteria

- AC-1: with the shared loop on, the requests a deployment makes for alerting and AD (counted by the meter) in every existing scheduler test equal the numbers they pin today; those tests pass unchanged apart from calling the kinds through the loop.
- AC-2: a due item makes no claim request while it waits: the claim is made by the worker that runs it, so an item queued behind busy workers has cost nothing.
- AC-3: no tenant has more than 2 items running at once, and a tenant with 100 due items does not delay another tenant's one due item past the first free worker (round-robin across tenants).
- AC-4: a full waiting queue (64) skips further due items and counts them; memory held by queued items is reserved before it is queued and the reservation fails closed.
- AC-5: a panicking run frees its worker and tenant slot (drop guard) and is reported as failed; the next slot runs.
- AC-6: an idle node (no registered tenant) makes the requests it makes today (the in-use marker read at each refresh) and no more; a tick with nothing due makes none.
- AC-7: with `serverless.jobs.enabled=false` the old per-plugin loops run, so both modes are tested.
- AC-8: stop joins the loop and the pool and calls each kind's `close` within the stop budget.

## Test plan

AC-2 to AC-5 and AC-8 are unit tests of the loop with a fake kind and a gate (written first, observed red). AC-1 and AC-6 are the existing alerting and AD scheduler and request-cost suites, run unchanged. AC-7 runs the same suites with the setting off.

## S3 request budget

Unchanged: refresh, claim and run requests are the schedulers' own; the loop adds none. A skipped item removes a claim request, never adds one.

## Switch

`serverless.jobs.enabled`, default on, as ADR 0103 section 6 (the first slice changes no request and no result; a run that was serial per node becomes parallel up to the pool, which is the measured benefit to confirm: a slow monitor no longer delays the others).

## Risks

Parallel runs of one tenant's monitors race on shared services (`AlertingService`): the per-tenant cap of 2 and the service's own locks bound it; a test runs two at once. A refactor of a 300-line tick can drop a branch (cron, backup grace): the existing cron and backup tests pin them.
