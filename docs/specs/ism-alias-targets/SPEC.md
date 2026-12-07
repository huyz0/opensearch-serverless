# Spec: ISM routes take aliases as targets

Compat gap ISM-1: stock expands patterns on `add`, `remove`, `change_policy`, `retry` and `explain`. A pattern would need a listing of the tenant's indices (a LIST a call, cost scaling with the index count), so patterns stay refused (400) by project decision.

## Decision

An alias or data stream among the named indices is replaced by its member indices, read from its register: one GET a name, up to 100 indices a request, duplicates dropped. Stock expands aliases too. Two independent reviews: ship this form; reject a listing scan; stored pattern bindings (auto-attach for future indices) are what `ism_template` already does at creation. Known limits: attach is a snapshot of the members (indices added to the alias later are not attached; use `ism_template`), and an alias over 100 members is refused with 400.

Cost: none for a literal index (only a name with no index record is looked up as an alias: one GET, then one GET per member); no LIST; idle indices unaffected. The existing ISM request-budget rows hold unchanged.

## Acceptance criteria

- AC-1: an alias target manages each member once (listed twice or also named literally counts once), `explain` and `remove` take it, and a wildcard stays 400.
