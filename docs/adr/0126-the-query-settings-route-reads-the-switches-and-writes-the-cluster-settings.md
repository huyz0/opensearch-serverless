# 0126: The query settings route reads the switches and writes the cluster settings

**Status:** Accepted after three independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice. All accepted the read and the authorization rows; on the write, two picked translating to cluster settings and one a 501, so the majority's choice stands.

## Context

Dashboards and clients call `GET|PUT /_plugins/_query/settings` for `plugins.sql.enabled`, `plugins.ppl.enabled` and `plugins.query.size_limit`. Here the switches are persisted cluster settings (`serverless.sql.enabled`, `serverless.ppl.enabled`) and `size_limit` is a node setting.

## Decision

1. `GET` answers the live switches and the node's size limit in stock's nested shape under `persistent`.
2. `PUT` translates the two enable keys into the cluster settings write, the same code path as `PUT /_cluster/settings` (register CAS, then the live switches flip). Any other key is 501, a malformed body 400.
3. Authorization: read as `cluster:monitor/state`, write as `cluster:admin/settings/update`, the privilege the cluster settings write needs.

## Alternatives rejected

A 501 on every `PUT`: honest but breaks stock clients for what is a one-line translation. A second write path of its own: duplicates validation and the CAS.

## Consequences

Cost is the same one register GET and one CAS PUT as a cluster settings write, at admin rate; no LIST, nothing per index. `transient` input lands in the register, which has no transient scope.
