# 0198: A write to a missing index makes it, as stock does, bounded per request

**Status:** Accepted after two independent reviews (2026-12-08): both found the design sound and asked for the fixes this change carries (a failed create asked once a name, a per-request cap, the 404 shape kept). One of them preferred the default `false`; the other did not object to `true`, and the stock-compatibility goal decides it.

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
