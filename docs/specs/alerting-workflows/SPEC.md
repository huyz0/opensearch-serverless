# Spec: alerting workflows (composite monitors)

Compat gap: `POST /_plugins/_alerting/workflows` and its routes answered 404. Behaviour recorded from the stock 3.10.0 plugin in `fixtures/stock-plugins/alerting-workflows.json` (recorder `alerting_workflows.py`).

## Decision

A workflow is an entry in the tenant's existing monitor index register (the one `alerting/<tenant>/monitors/_index`), with its body in an immutable content blob like a monitor's and its delegate ids in the entry (`d`). Alternatives: a second register for workflows (a second read on every monitor write and delete for the delegate check, and a second scheduler discovery path), and the delegate list only inside the body (a delete of a delegate would read every workflow body). Two independent reviews agreed on the in-index entry. A delete of a monitor, the `associated_workflows` of a get, and the delegate check of a put all read the one index and need no extra request.

Cost: a workflow put is a monitor put (index read and swap, one body write). A run reads the index once, each delegate body once, and writes one alert-set swap a trigger that changed; no LIST, nothing per elapsed time. Workflows count against the tenant's 1,000-entry cap. A scheduled workflow is claimed per (tenant, id, slot) exactly as a monitor.

## Acceptance criteria

- AC-1: `POST|PUT|GET|DELETE /workflows[/{id}]` answer the plugin's shapes and validation messages (name, delegates, orders, unknown delegate 403, unknown type 500, schedule unit, `if_seq_no` conflict 409).
- AC-2: a delegate cannot be deleted while a workflow names it (403); deleting a workflow with `deleteDelegateMonitors=true` deletes the delegates no other workflow names.
- AC-3: `GET /monitors/{id}` lists `associated_workflows` as `{id, name}`.
- AC-4: `POST /workflows/{id}/_execute` runs the delegates in order and evaluates each chained trigger's expression (`monitor[id=..]`, `&&`, `||`, `!`, parentheses); `dryrun` writes no alerts.
- AC-5: a chained trigger that holds opens one workflow alert (`monitor_id` empty, `workflow_id` set, `associated_alert_ids` the delegates' alert ids); a repeat keeps it active, a cleared trigger completes it.
- AC-6: `POST /workflows/{id}/_acknowledge/alerts` acknowledges chained alerts and reports unknown ones as failed.
- AC-7: `GET /monitors/alerts?workflowIds=` returns the workflows' alerts.
- AC-8: an enabled workflow runs on its schedule through the monitor scheduler.
- AC-9: the stock recording replays with only the listed gaps.

## Gaps

- Delegate findings are passed forward to a delegate that names its source: [alerting-workflow-chain](../alerting-workflow-chain/SPEC.md). Chained-trigger actions are sent: [alerting-workflow-actions](../alerting-workflow-actions/SPEC.md).
- `associated_workflows` is listed in the order stored; the plugin's order follows its search and no workflow field (replay steps 47 and 51).
- The names of the workflows listed come from at most the first 10 bodies read.
- Acknowledging an unknown workflow id is not an error.
