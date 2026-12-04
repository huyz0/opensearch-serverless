# Refuse tenant namespaces that are not isolated

## Change

The node advertises multi-tenancy off and does not rewrite saved-object indices
into isolated tenant namespaces. After checking membership, a named/private
tenant selection therefore returns 501 `unsupported_operation_exception` before
any route runs, for administrators too. It must never claim isolation merely
because the caller is entitled to the name. Unknown/ungranted tenants remain
403, malformed headers 400 and invalid credentials 401.

The explicit shared global namespace (`global_tenant`, `global`, `__global__`,
empty) remains available when granted, and a request with no tenant is unchanged.
A read-only global selection refuses every index write, including alias names,
rather than look up whether each alias targets a Dashboards index. Reads (including metadata get, mappings, analysis and validation) are
classified by action, not HTTP verb. Stock's narrower saved-object-only write
rule would require target resolution in this guard and is not claimed.

## Acceptance criteria

- AC-1: Authorized named/private selections return typed 501 on data, security and unknown routes; an administrator cannot bypass the refusal. No request reaches or mutates a shared saved-object namespace under a supposedly isolated tenant name.
- AC-2: Missing membership remains 403, malformed/duplicate selection 400, missing/wrong credentials 401. Global aliases are served only by explicit role/admin grants, independent of a private username equal to `global_tenant`; a read-only grant cannot become writable through that collision. An absent header preserves existing behavior.
- AC-3: A read-only global selection refuses direct and alias-based index writes, including non-Dashboards names, while reads work. The refusal never performs an alias-target lookup.
- AC-4: Two independent HTTP nodes over one emulator give the same refusals. After warming policy, repeated refused selections add exactly zero requests and zero read/written bytes, with no LIST, write fan-out, timer or new cache.
- AC-5: If policy changes after admission, route authorization rechecks tenant membership against the same held snapshot that supplies route permissions. Removing a global tenant grant cannot turn a selected request into an unrestricted one, even when an independent index permission remains. The refusal precedes the handler on index and open routes and adds zero warm store requests or bytes.

## Cost and bounds

Membership comes from the existing bounded policy snapshot. New checks use only
the already parsed tenant and action. The route authorizer reuses its held
snapshot for membership and its read-only decision rather than loading another
configuration or ignoring a revoked grant. Cold/refresh behavior, policy-update
fan-out and recovery are unchanged; warm/idle extra requests and bytes are zero.
Refusing all index writes in a read-only selection protects aliases without a
per-request metadata lookup. No per-index or per-tenant polling or namespace
allocation is added. Unsupported responses are fixed bounded JSON.

## Compatibility and rollout

This deliberately replaces the prior permission-only selection behavior. It
does not implement tenant isolation or enable it. All serving nodes must be
upgraded before relying on the new refusal; old binaries may still accept a
header without isolating data. Stored tenant policy and authinfo entitlements
remain configuration, while the effective tenancy capability stays off. No
storage format, setting or distributed protocol changes.
