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

## Amendment: refuse unisolated namespaces (2026-12-04)

Status: Accepted after two independent security/quality reviews. This amendment supersedes the
permission-only selection and index-prefix read-only rules above.

The present security requirement preserves tenant isolation and prefers explicit
refusal when safe parity would exceed the request budget. Membership alone
cannot provide isolation. After authentication and membership checks, every
named/private selection therefore returns typed 501 before any route, including
for administrators. Only an explicit role/admin shared global grant is served; a private username
equal to `global_tenant` cannot supply or upgrade it. Capability
responses continue to advertise multi-tenancy off. No header preserves ordinary
index authorization.

A read-only global selection refuses every index write by action. Looking only
at `.kibana*` spelling permits writes through arbitrary aliases. Resolving all
alias targets on each request would add metadata reads and race with changes;
refusing index writes is the safe lower-cost alternative. POST reads remain
reads. No new switch permits the unsafe behavior.

The guard adds zero warm/idle store requests, bytes, writes or update fan-out;
it uses the existing bounded policy snapshot. Two-node emulator tests meter the
warm path. No format or distributed protocol changes. All serving nodes must be
upgraded before relying on the new refusal because old binaries may still
accept nonisolated selection. Tenant documents remain administrable as policy;
their existence does not enable an isolated namespace.

The route authorizer revalidates tenant access against the same held policy
snapshot it uses for route permissions, before any handler or action grant is
considered. It carries that checked access into the read-only decision. A policy
update between admission and authorization must not combine an earlier tenant
admission with a later missing tenant grant to bypass the read-only rule. Tenant
lookup errors remain refusals rather than becoming an absent selection. This
uses the configuration the authorizer already holds, with no new store read,
cache, version mechanism or propagation cost. Admission and authorization share
the same bounded error rendering; unsupported tenants retain their typed 501
and privilege-denial audit category.
