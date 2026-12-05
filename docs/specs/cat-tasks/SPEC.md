# Spec: `GET /_cat/tasks`

Stock lists running tasks as a cat table; exporters and ops tooling call it. Here it answered 400 (compat report headline 6).

## Acceptance criteria

- AC-1: `GET /_cat/tasks` answers one row per task `GET /_tasks` lists for the caller, with stock's columns (`id`, `action`, `task_id`, `parent_task_id`, `type`, `start_time`, `timestamp`, `running_time_ns`, `running_time`, `node_id`, `ip`, `port`, `node`, `x_opaque_id`), honouring `v`, `h`, `s`, `format=json` and `actions`; a running time prints in its largest unit.

## Cost

None: it reads the node's own task table, as `GET /_tasks` does. No blob request.

## Not covered

Other nodes' tasks (`nodes`), `detailed` and `parent_task_id` are accepted and change nothing; `ip` and `port` are null because the task table does not hold them; `parent_task_id` is always `-` (no task has a parent here).
