# Spec: alerting workflow actions

Compat gap: the actions of a workflow's chained trigger were never sent (spec alerting-workflows, Gaps). Behaviour probed on the stock 3.10.0 plugin with a webhook notification channel: an action of a chained trigger is sent when its workflow alert is active (new or still active), every run unless throttled; the alert's `action_execution_results` records the send; the message context holds `ctx.monitor` (`_id`, `name`, `enabled`), `ctx.periodStart`, `ctx.error`, `ctx.alertGeneratingMonitors` (the delegates that triggered) and `ctx.monitorIdToAlertIdsMap`.

## Decision

The chained trigger's actions go through the same sender, throttle, record-before-send and ERROR-on-failure path as a monitor's actions (`notify::due`), inside the same alert-set swap that records the chained alert; the sends happen after the swap, once each. No new request on a run: the actions ride on the swap the chained alert already makes, and a run with nothing due writes nothing more (apart from the swap that returns an ERROR alert to ACTIVE, below). A send is recorded before it is made, so a crash between the swap and the send loses it (at most once); a failed send moves the alert to ERROR in a second swap and is sent again on the next run, not at once. A chained alert in ERROR (only a failed action puts it there) returns to ACTIVE with its error cleared when its trigger holds again. Throttles count from the run's period end. An alert keeps the execution id of the run that opened it, so the NEW and DEDUPED kinds of an action policy hold.

## Acceptance criteria

- AC-1: an ACTIVE chained alert sends each action of its trigger with the context above, throttled by `throttle_enabled`/`throttle`, and records the send in the alert.
- AC-2: an action with an `actionable_alerts` policy of `DEDUPED` is sent from the second run on, one of `NEW` only on the first.
- AC-3: a failed send moves the alert to ERROR and the action is sent again on the next run.

## Gaps

- `ctx.periodStart` is the wall-clock start of the run, not the start of its period; `ctx.error` is always null.
- The context also carries `alert` and `trigger` (the stock context has neither), so a template using them renders here and renders empty in stock; `ctx.monitor._version`, `ctx.results` and `ctx.monitorIdToAlertIdsMap` entries as stock lists them are not all present (`results` is absent).
- `action_results` in the execute answer of a workflow stays empty.
- Per-execution action policies on a chained trigger are served as on a monitor; stock behaviour for them is not recorded.
- A manual `_execute` throttles from the wall clock and a scheduled run from its period end, as a monitor does; a manual run can hold the next scheduled run's action longer than its window.
- An action sent for a completed alert has no alert to record a failed send on, so that failure is dropped, as a monitor's is.
- Reviews: both accepted the superset context (a template written for stock only names keys stock has).
