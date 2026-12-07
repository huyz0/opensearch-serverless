# Spec: alerting workflow actions

Compat gap: the actions of a workflow's chained trigger were never sent (spec alerting-workflows, Gaps). Behaviour probed on the stock 3.10.0 plugin with a webhook notification channel: an action of a chained trigger is sent when its workflow alert is active (new or still active), every run unless throttled; the alert's `action_execution_results` records the send; the message context holds `ctx.monitor` (`_id`, `name`, `enabled`), `ctx.periodStart`, `ctx.error`, `ctx.alertGeneratingMonitors` (the delegates that triggered) and `ctx.monitorIdToAlertIdsMap`.

## Decision

The chained trigger's actions go through the same sender, throttle, record-before-send and ERROR-on-failure path as a monitor's actions (`notify::due`), inside the same alert-set swap that records the chained alert; the sends happen after the swap, once each. No new request on a run: the actions ride on the swap the chained alert already makes, and a run that sends nothing writes nothing more. Two independent reviews: see the PR.

## Acceptance criteria

- AC-1: an ACTIVE chained alert sends each action of its trigger with the context above, throttled by `throttle_enabled`/`throttle`, and records the send in the alert.
- AC-2: a failed send moves the alert to ERROR and the action is sent again on the next run.

## Gaps

- The context also carries `alert` and `trigger` (the stock context has neither), so a template using them renders here and renders empty in stock; `ctx.monitor._version`, `ctx.results` and `ctx.monitorIdToAlertIdsMap` entries as stock lists them are not all present (`results` is absent).
- `action_results` in the execute answer of a workflow stays empty.
- Per-execution action policies on a chained trigger are served as on a monitor; stock behaviour for them is not recorded.
