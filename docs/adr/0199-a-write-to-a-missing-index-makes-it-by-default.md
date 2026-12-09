# 0199: A write to a missing index makes it, as stock does, bounded per request

**Status:** Accepted after three independent reviews (2026-12-08). The first two found the design sound and asked for the fixes this change carries (a failed create asked once a name, a per-request cap, the 404 shape kept); they split on the default (one for `false`). A third tie-break review chose `true`, so the majority is `true`: stock compatibility, with the cap and the operator setting as the bound. Operators of very large clusters should set a `+prefix*,-*` pattern.

## Context

Stock `action.auto_create_index` defaults to `true`: `POST /logs-1/_doc` or a `_bulk` line for a new index creates it. Stock clients, Dashboards and every logging shipper rely on it. This node answered 404. At millions of indices a typo or hostile name makes a permanent index, so the default is a real choice.

## Decision

- The key is the stock `action.auto_create_index`, a persisted dynamic cluster setting (ADR 0191), default `true`, `false` or `+`/`-` patterns, first match decides.
- A write that names a missing index creates it as `PUT /{index}` does (templates, defaults, ISM hook, lifecycle event). It costs one create on a miss and nothing on a hit.
- Bounded: one request makes at most 100 indices; a name is asked once per request, whether it was made, refused or failed.
- A request with a security identity never auto-creates (its miss stays a 404) until the security rules answer who may create.
- `_update` and deletes do not create.

## Alternatives rejected

Default `false` (safer at scale, but every stock client that indexes into a new name breaks until an operator changes a cluster setting; an operator who wants it off sets one value). Creating from a detached background task (a write must see its index at once).

## Addendum: callers with a security identity

A write by a caller with an identity makes a missing index only when `SecurityGate` (`crates/node/src/doc_route/auto_create_gate.rs`) finds `indices:admin/auto_create` granted on that exact name by the caller's roles, and the system-index guard lets the caller name it. The gate runs before the creator, so a refused name is never made; an unreadable security configuration refuses (503); a node with security on and no gate bound makes nothing. This is stock's check (a separate `AutoCreateAction` after the write permission) and no looser than `PUT /{index}`, which needs `indices:admin/create`. The tenant read-only check is not repeated: the write route's own rule already refused a read-only tenant before the handler ran. Not done: the denial is not audited; aliases in a create body stay 501 for an identity, because every alias route is `all_access`-only here (two of three reviews, the third said build with `indices:admin/aliases`, which would be looser than `POST /_aliases`).
