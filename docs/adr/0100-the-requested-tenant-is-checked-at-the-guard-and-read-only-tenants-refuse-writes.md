# 0100: the requested tenant is checked at the guard and read-only tenants refuse writes

**Status:** Accepted after independent review, 2026-12-01

## Context

Dashboards multi-tenancy names a tenant per request. Stock rewrites saved-object index names per tenant and checks the tenant against the caller's roles. Rewriting indices would put a data-path transform in every request and widen the strangler's scope; the owner chose selection and permissions only (2026-12-01).

## Decision

The guard reads the requested tenant (header, else parameter; at most 256 bytes), resolves the aliases, and checks it against the caller's tenant set computed from the cached configuration. A tenant outside the set is 403 before any route runs; malformed or conflicting forms are 400. A tenant held only through `kibana_all_read` refuses a write action (by route action, not verb) on the configured Dashboards index pattern, checked where the index expression is resolved. `authinfo` echoes the request. No store request, no stored state.

`global_tenant` is granted by roles, as on stock, not unconditionally. No switch: the check refuses only what stock refuses.

## Alternatives rejected

- Rewriting saved-object indices per tenant: a transform in every Dashboards request and a new index set per tenant; defer until asked.
- Ignoring the header: lets a caller name a tenant it may not use once a later slice scopes by it.

## Consequences

A caller can still reach `.kibana*` through a role's index permissions, as before; the index-permission checks of slices 8a and 8b still apply. Tenant isolation of saved objects is not provided by this slice; the check and the read-only rule are.
