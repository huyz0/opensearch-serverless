# Plugin REST context refusals

The plugin SDK carries a stored-principal attribution name, without the REST
`securitytenant` selection or token identity and backend roles. Plugin REST
routes refuse a supplied `securitytenant` header, including an empty value, or
any identity whose `token_roles()` is present, including an empty role list,
with 501 `unsupported_operation_exception`. The refusal precedes the plugin
handler reading or buffering the body and SDK invocation. The HTTP edge may
still perform its existing bounded drain. The selector refusal also applies
with Security disabled.

When Security is enabled, admission and route authorization still run first:
failed authentication is 401, malformed selection is 400 and forbidden tenant
membership is 403. This refusal adds no new audit category or audit parity.
Stored callers without the header, and calls with no identity when Security
is disabled, retain the existing principal-only SDK contract.
Multi-tenancy is not implemented by this change.

## Acceptance criteria

- AC-1: A selected plugin HTTP request cannot combine an earlier global tenant grant with later whole-index permission. The isolated fixture proves the earlier snapshot grants all-access but its conflicting masked-field grant refuses a whole-index read. After real route authorization, supported management updates remove global tenancy first and then remove the conflicting restriction. The later snapshot permits a whole-index read but denies global tenancy. The selected request is typed 501 before any plugin callback or backend execution; a no-header request still succeeds.
- AC-2: A header's presence is sufficient, including an empty value, case variants and duplicates. A selected request with a body over the plugin ceiling is 501 before the plugin handler reads or buffers it, with no callback; the HTTP edge retains its existing bounded drain. With Security enabled, existing 401/400/403 admission ordering is preserved.
- AC-3: Refusal adds exactly zero warm store requests, read bytes or written bytes after the fixture's policy update. No configuration read, cache, timer, policy format or update fan-out is added. Idle request cost stays zero.
- AC-4: A token-sourced plugin call cannot acquire a same-named stored user's grants after route authorization. A precisely labeled synthetic typed-admission fixture uses the real route authorizer, supported management APIs and actual plugin/host search path. It removes token grants before creating the stored user, proves that the new policy denies the token but allows the stored identity, and requires typed 501 before callback/backend execution with zero extra warm requests or bytes. The stored no-header call remains successful. A token identity with an empty backend-role list is refused too.

## Cost and alternatives

The check uses the already-parsed headers and immutable typed request identity.
Its only new allocation is the bounded typed error. Cold/warm storage reads,
writes, update propagation and recovery retain their existing costs. There is
no per-request S3 polling, LIST, per-index or per-tenant task.

An all-access route grant is insufficient: another overlapping role may make
the whole-index scope inconsistent. Finishing under one complete earlier policy
cannot justify combining that tenant grant with a later unrestricted scope.
Transporting immutable selection through every SDK callback would need a
separate versioned context design. Explicit refusal preserves fail-closed
behavior without adding that infrastructure or storage cost.

A name alone cannot preserve the distinction between a token identity and a
stored user created during the call. Token-sourced plugin REST invocation is
therefore explicitly unsupported, instead of silently reinterpreting the name.
The synthetic fixture verifies the identity-propagation boundary, not JWT or
LDAP authentication or cryptographic verification. No SDK or ABI is changed.

## Rollout

All serving nodes must be upgraded before relying on these refusals. During a
mixed-version rollout, an older node may still invoke the SDK with unsupported
tenant or token context.
