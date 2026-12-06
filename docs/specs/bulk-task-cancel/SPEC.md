# Cancel running tasks by selector

OpenSearch 3.10.0 registers both forms in [RestCancelTasksAction](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestCancelTasksAction.java). The bulk form cancels matching running tasks visible to the caller. Each owner applies the mutation to its own in-memory registry. A node can ask peers for a cancellation using the leases it already holds, with the same authenticated user as the original request.

[ADR 0072](../../adr/0072-tasks-are-node-local-memory-with-no-blob-requests.md) governs the registry and result lifetime. [ADR 0051](../../adr/0051-authorization-at-the-route-by-action-table.md) governs the route's authorization.

## Acceptance criteria

- AC-1: `POST /_tasks/_cancel` accepts `nodes`, `actions`, `task_id`, `parent_task_id`, `group_by` and `wait_for_completion`. A malformed task ID, invalid grouping or invalid boolean gets stock's error. The route rejects unused parameters before it cancels any task. A role selector follows stock boolean parsing, including its treatment of whitespace.
- AC-2: The default group contains a `nodes` object. `group_by=parents` uses a `tasks` object keyed by full ID and `group_by=none` uses a `tasks` array. An owner with no matched tasks does not appear in the result. JSON task keys escape special characters in the owner ID.
- AC-3: The owner cancels visible running tasks matched by the action and task selectors. The registry holds only top-level serverless jobs, so a parent selector matches no task. A completed task is unaffected. Running tasks for other users stay invisible and unaffected.
- AC-4: When `wait_for_completion=true`, the response waits for the canceled jobs to end, subject to the existing task wait cap. The accepting node sends cancellation to all selected owners before asking any owner to wait. A response includes the tasks selected for cancellation even if they finish during the wait.
- AC-5: Node selectors use held membership. An explicit task ID addresses its owner, regardless of the node that accepted the HTTP request. An unavailable addressed node is reported in `node_failures`. The forwarding request is signed and each recipient acts on its own registry.
- AC-6: The route does zero object-store operations. Reserve memory for decoded selectors, peer IDs and bounded owner responses before mutating. Cap concurrent peer requests and use the existing bounds on waiters, tasks per node and task record size.
- AC-7: The HTTP route requires the stock `cluster:admin/tasks/cancel` action. Peer cancellation retains the original user and rechecks visibility before changing any task.
