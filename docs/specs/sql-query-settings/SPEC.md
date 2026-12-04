# Spec: SQL query settings route

See [ADR 0126](../../adr/0126-the-query-settings-route-reads-the-switches-and-writes-the-cluster-settings.md).

Stock Dashboards and clients read `GET /_plugins/_query/settings` (compat report SQL-5); it had no handler here.

## Acceptance criteria

- AC-1: `GET /_plugins/_query/settings` answers `{"persistent":{"plugins":{"sql":{"enabled":b},"ppl":{"enabled":b},"query":{"size_limit":n}}},"transient":{}}` from the node's live switches and size limit.
- AC-2: `PUT /_plugins/_query/settings` writes `plugins.sql.enabled` and `plugins.ppl.enabled` (flat or nested, `persistent` or `transient`) as the cluster settings `serverless.sql.enabled` and `serverless.ppl.enabled`, through the same write as `PUT /_cluster/settings`, so the switch follows live; any other setting is 501 (`plugins.query.size_limit` is a node setting), a body that is not an object is 400. Cost: the same one register GET and one CAS PUT as a cluster settings write.
- AC-3: both routes have an authorization row (`every_registered_route_has_an_action_row`): read as `cluster:monitor/state`, write as `cluster:admin/settings/update`.

## Not covered

`plugins.query.memory_limit` and the other stock `plugins.query.*` names; `_plugins/_sql/stats` and `_ppl/stats` (per-node counters would be state the node does not otherwise keep).

## Notes

- The read shows everything under `persistent`; `transient` is always empty, so a transient cluster setting is not shown.
- `transient` input is written to the register, which has no transient scope.
- `size_limit` is a node setting, so two nodes may answer differently.
