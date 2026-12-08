# Delete a completed task result

A caller can remove the retained result of a completed task through the stock DELETE route. The result lives in the bounded task registry governed by [ADR 0072](../../adr/0072-tasks-are-node-local-memory-with-no-blob-requests.md). Task results expire and disappear when their node restarts.

## Acceptance criteria

- AC-1: DELETE `/_tasks/{task_id}` removes the caller's completed task result and releases its reservation. It returns stock `{"acknowledged":true}` and subsequent reads and deletes return 404. Malformed task identifiers and unknown operation parameters are 400.
- AC-2: DELETE returns stock 409 for a visible running task. It leaves the task running and leaves its result available on completion. Another identity cannot see or delete the task. The delete action describes only tasks with a matching owner.
- AC-3: Delete uses the stock cluster action. For another node's id it uses one signed transport request to the live owner. The read and cancel wire format stays compatible. A missing owner returns the stock 404 shape, and a transport failure returns 503.
- AC-4: The operation adds no object-store calls or timer. The task lock serializes deletion against completion, expiry, reads and other deletes.

The task registry retains direct results in memory. Child-task relationships will need their own integration before the stock check for existing children can be applied.

[Stock REST action](https://github.com/opensearch-project/OpenSearch/blob/3.10.0/server/src/main/java/org/opensearch/rest/action/admin/cluster/RestDeleteTaskAction.java).
