# Tasks for by-query and reindex: wait_for_completion=false, GET and cancel

## Serves

The by-query and reindex follow-up: `wait_for_completion=false` on `_delete_by_query`, `_update_by_query` and `_reindex`, with `GET /_tasks`, `GET /_tasks/{id}` and `POST /_tasks/{id}/_cancel`. Decision: [ADR 0072](../../adr/0072-tasks-are-node-local-memory-with-no-blob-requests.md). Builds on [node-delete-by-query](../node-delete-by-query/SPEC.md), [node-update-by-query](../node-update-by-query/SPEC.md) and [node-reindex](../node-reindex/SPEC.md).

## Change

- `oss-node`: a `tasks` registry (in memory, bounded as the ADR says) and the routes. A request with `wait_for_completion=false` registers a task, runs the walk on its own thread, and answers 200 `{"task":"<node_id>:<n>"}` without waiting for the walk. Validation (parameters, body, missing index, switch) runs before the task starts, so those refusals stay synchronous.
- `GET /_tasks/{id}`: `{"completed":false,"task":{...}}` while running (no `status`: counts are in the finished `response`); when finished `{"completed":true,"task":{...},"response":{...}}` with the answer the synchronous call would have sent, or `"error":{...}` when it failed. The `task` object holds `node`, `id`, `type` `transport`, `action` (`indices:data/write/delete/byquery`, `.../update/byquery`, `.../reindex`), `description`, `start_time_in_millis`, `running_time_in_nanos`, `cancellable: true` and `cancelled`.
- `POST /_tasks/{id}/_cancel`: sets the flag and answers `{"nodes":{"<node>":{"tasks":{"<id>":{...}}}}}`; a finished task is 404.
- `GET /_tasks`: this node's running tasks (not the finished ones, not synchronous requests), as `{"nodes":{"<node>":{"tasks":{...}}}}`; `actions` filters by exact action name or `*` suffix. Other parameters are refused 400.
- A cancelled task finishes with the counts so far and `"canceled":"by user request"` in its response; the task's `completed` is true.
- A task id that names another node is answered by that node: the read or cancel is sent over the transport (`internal:serverless/tasks/call`, signed, to the node's lease this node already holds, so no request to the store) and the node's status and body are relayed. The node that runs the task answers only from its own tasks, so a call is never forwarded twice. With no lease for the node, or no forwarding wired, the id is 404 "cannot reach" naming the node; a failed call is 503.
- Refused: a malformed id (400), a 33rd running task (429), `wait_for_completion` on `GET /_tasks/{id}` (400, unsupported).
- Not served: cluster-wide listing (`GET /_tasks` lists this node's tasks), `detailed`, `group_by`, `parent_task_id`, `timeout`, a result after a restart.

## Acceptance criteria

- AC-1: `wait_for_completion=false` returns a task id while the walk's gate is still closed (the test holds it), and the work then finishes in the background; `GET /_tasks/{id}` then answers `completed: true` with the same counts the synchronous call gives, and for `_reindex`, `_update_by_query` and `_delete_by_query` alike.
- AC-2: while the task runs `GET /_tasks/{id}` answers `completed: false` with the task's action and description, and `GET /_tasks` lists it, filtered by `actions`, and no longer lists it once finished.
- AC-3: cancel stops a running task within a page, the task reports `canceled` and the documents of the pages already done; cancelling a finished or unknown task is 404.
- AC-4: a failing task (script error) is `completed: true` with `error`; a refusal found before the task starts (missing index, bad parameter, switch off) is still the synchronous status.
- AC-5: bounds: a 33rd running task is 429, as is one the `RequestBodies` pool cannot reserve for; only the 128 newest finished tasks are kept; a finished task older than the TTL is gone; an entry over 64 KiB keeps its counts and drops its failures, and a long description or error is truncated.
- AC-6: a task's thread that panics frees its slot and the task reads `completed: true` with `error`; ids start from the process's start time, so a fresh registry never reuses an id of a past one.
- AC-7: an id of another node is 404 naming it, a malformed id 400, and the blob store's request count after a background task equals that of the same request made synchronously.
- AC-9: a read and a cancel of a task id of another node are answered by that node over the transport and relayed with its status and body (including its 404 for an unknown or finished task); an id of a node with no live lease, or with no forwarding, is 404 naming it.
- AC-8: `docs/compatibility.md` records each difference: results kept in memory only and lost at restart, this node's tasks only (no forwarding), running tasks only in the listing, no `status` while running.
- AC-10: `GET /_tasks/{id}?wait_for_completion=true&timeout=` answers the finished task once it ends (at most about a second later), a 504 `timeout_exception` naming the task at the deadline, a 404 or other refusal at once, retries a 503 until the deadline, clamps `timeout` to `serverless.tasks.wait.max` (default 300 s), holds at most 64 waits (the 65th is 429) and releases a slot on every exit; a bad flag is 400 (`by_query::tasks_wait::tests`, `tests/server/tasks_route.rs`). Cost: no blob request; a relayed 30 s wait is about 35 transport calls; one thread a wait, bounded by 64.
- AC-11: `GET /_tasks/{id}` of a running by-query task carries core's `status`, updated after each document by the walk (`total` the documents visited so far; `deleted`, `updated` or `created` by the action; `canceled` once a cancel was asked for), the finished task's read keeps the final counts, a listing and a cancel leave it out unless the listing is `detailed=true` (this node's tasks under `nodes=_all` too, not a peer's), the changes split as the request's own response splits them (`updated`, `created`, `deleted`), the counts of a running task are read field by field and so approximate, and a scheduled run has none. Cost: one relaxed atomic store a count a document; no request.
- AC-12: a listing and a cancel name their node with its lease's `name`, `transport_address`, `host`, `ip`, `roles` and, when it has a zone, `attributes`, and fall back to the node id as the name when no lease is held.
- AC-13: a by-query task belongs to the user who submitted it: `/_tasks` (list, `nodes=_all`, get, cancel, wait) and the finished result show and stop it only for that user, anyone else gets an empty listing or the 404 of a missing task, and every call this node makes to a peer for a caller names that user (`viewer`) so the owner reaches it through any node. A scheduled run and a plugin's job have no such owner ([job-framework](../job-framework/SPEC.md) AC-23). With security off every caller is the one anonymous user. A peer that predates the field sees no owned task, so an owner reading through it gets 404 until it is upgraded.
- AC-14: `POST /_tasks/{id}/_cancel` takes `wait_for_completion` (`true` or `false`, else 400), `timeout` and `reason`. With `wait_for_completion=true` the cancel is made once, then the task is read as `GET /_tasks/{id}?wait_for_completion=true` reads it until it has ended (a task gone from the finished set has ended too), and the answer is the cancel's own; the deadline is a 504 `timeout_exception`, and a cancel that is refused (a task that is not running, another user's) answers at once without waiting. `reason` is accepted and not recorded. A cancel by ID refuses `actions`, `nodes` and `parent_task_id` as unrecognized parameters. The [bulk cancellation route](../bulk-task-cancel/SPEC.md) accepts these selectors. Cost: as AC-10, no blob request.
- AC-15: `GET /_tasks` takes `group_by`: `nodes` (the default, tasks under their node), `none` (`{"tasks":[...]}`) or `parents` (`{"tasks":{id:task}}`; no task has a parent, so each is a root); any other value is a 400. `parent_task_id` and `wait_for_completion` on the listing stay refused as unrecognized (two independent reviews, 2026-12-05, agreed). Cost: as AC-10, no blob request.

## Test plan

`crates/node/src/by_query/tasks/tests.rs` unit tests for the registry bounds with an injected clock; `crates/node/tests/server/tasks_route.rs` over the by-query rig, the walk held on a gate the test opens so a running task and a cancel are observable.

Cancellation wait tests acknowledge that the worker entered the closed match
gate before expecting a timeout. Successful waits use a fresh held task and
observe its cancellation while incomplete before releasing it. A task ID or a
fixed sleep does not establish either execution state; the public deadlines
and expected statuses remain unchanged.

## S3 request budget

None added: no task state is read or written to a blob; the walk's own requests are as in the by-query specs.

## Bounds

32 running (a thread each, detached; shutdown does not wait), 128 finished, every entry 64 KiB and reserved from the `RequestBodies` pool (10 MiB at most), a TTL of 1 hour checked on access; a cancel stops within one page of at most 1,000 documents (the walk's `BATCH_SIZE`).

## Switch

None (ADR 0072): the registry has no measured downside.

## Risks

- A result is readable only on the node that ran it and until restart or the TTL.
- A cancelled walk may finish the page it is in.
