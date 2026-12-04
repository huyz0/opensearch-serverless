# 0122: The Dashboards login routes report tenancy off

**Status:** Accepted after two independent reviews, 2026-12-04. Each reviewer was briefed with the code and the options, not the author's choice, and both picked the same one.

## Context

The Dashboards security plugin calls `GET /_plugins/_security/dashboardsinfo` at login and `GET|PUT /_plugins/_security/api/tenancy/config` on its multi-tenancy page; all answered 400 "no handler", which breaks login on a security-enabled node. Multi-tenancy here is a header check only: saved objects are not isolated per tenant, and the node's `securityconfig` already reports it off.

## Decision

1. `dashboardsinfo` answers any authenticated caller (`Rule::Open`, as `authinfo`): constants for the tenancy-off node, plus the caller's own name. Nothing is exposed that `authinfo` does not.
2. `tenancy/config` GET answers administrators with the same tenancy-off values; others get the plugin's 403. The route is administrator-only by the authorization table and again in the handler.
3. `PUT tenancy/config` by an administrator is 501 `not_implemented`: stock accepts it, this node cannot honour it, and a 403 "Access denied" would misreport why. Accepting and storing it was rejected because nothing would enforce the setting and Dashboards would show tenancy as on.
4. The tenancy values equal the `kibana` block of the recorded `securityconfig` answer; a test keeps the two from drifting.

## Consequences

- Dashboards login works against a security-enabled node; its tenant switcher shows tenancy off.
- The key sets of both answers are from the plugin source as remembered, not a recording; the spec says so.
- No object-store request: the answers come from constants and the cached authentication snapshot.

## Reviewers

Both picked this option (any signed-in caller for `dashboardsinfo`, administrators for the config read, 501 on the write) and verified the authorization rows. Their notes: the constants duplicate `securityconfig`'s block (now tested); the no-credentials 401 depends on the guard (pinned by the existing test); the unverified key sets stay flagged.
