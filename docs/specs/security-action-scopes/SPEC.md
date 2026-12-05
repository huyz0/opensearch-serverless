# Read scopes use the authorized action

## Change

The security read-scope hook takes the action being executed. Search and count
use `indices:data/read/search`; explain, term vectors and multi term vectors use
their own `explain`, `tv` and `mtv` actions, matching their authorization table.
The same action selects DLS, hidden and masked fields. A separate unrestricted
search grant cannot lift restrictions on another action. A document-read grant
does not require a separate search grant.

## Acceptance criteria

- AC-1: With unrestricted search and DLS on explain/tv/mtv, safe stored term-vector requests hide disallowed documents and return allowed ones; DLS explanations are refused. Search remains unrestricted.
- AC-2: An unrestricted explain grant, or a DLS tv/mtv grant with both statistics flags false, works without a search grant. Search is still 403.
- AC-3: FLS or masking on a document action cannot be lifted by an unrestricted search permission. Explain refuses references to protected fields; term vectors refuse scopes whose fields they cannot protect.
- AC-4: Existing search/count DLS/FLS, unrestricted document reads and the route/action enumeration pass. Existing DLS document tests use the explicit safe subset.
- AC-5: DLS term vectors refuse default/explicit field statistics, term statistics and artificial documents with typed 403 security exceptions, including multi-item overrides. DLS explain refuses whole, including scoring queries, so it cannot expose unfiltered corpus statistics.
- AC-6: If policy changes after route authorization, read-scope computation rechecks the requested tenant against the same held snapshot selecting index filters. Removing a global tenant grant before broadening an index role cannot produce an unrestricted selected read. Refusal precedes use of the returned view, adds zero warm storage requests or bytes, and preserves no-tenant behavior under the current policy.
- AC-7: SQL/PPL name guards receive the immutable requested tenant and check it against the same held configuration authorizing statement indices. If global tenancy is removed after body-route authorization but before index permission is granted or broadened, normal and explain requests refuse before mapping/search execution, with zero extra warm storage requests or bytes. No-header requests retain their current-policy permissions; SQL/PPL still refuse unsupported DLS grants.
- AC-8: A plugin's whole-index guard refuses a mask-only grant as well as DLS and hidden-field restrictions, because its backend carries no security view. The plugin adapter keeps the SDK's stored-principal attribution separate from REST tenant selection; it never treats the principal name as a selector. A selector supplied to the extended guard is checked against its existing configuration before whole-index permission.

## Cost and bounds

No shared state, format, timer or cache changes, and no object-store call is
added. Unsupported restricted requests return before shard execution. A scope still
reads the existing node policy snapshot once, with its existing lazy refresh,
backoff and staleness bounds. The extra action is a borrowed static string, with
no allocation. Warm-path extra S3 requests, bytes and writes: zero. Update fan-out
and idle requests are unchanged (no new propagation). Existing bounded DLS
substitution and scope compatibility/refusal rules apply.

The read-scope check uses its existing configuration for both tenant membership
and index filtering, without another configuration read. A routed request
exposes the same allocation-free bounded raw-header parser as admission and
authorization, including duplicate, encoding, control and length refusals.
SQL/PPL forwards that same requested tenant to its name guard. The built-in
guard reuses its existing configuration for membership and index permissions;
it adds no configuration read or store call. Refusals keep the existing 403
SQL security-error shape and audit behavior.

The plugin host search API carries a stored-principal attribution name,
without the REST tenant selector or token identity. Its adapter passes explicit
absent selection, protected by `PluginRoute` refusing any supplied selection or
token identity before SDK invocation
([plugin-rest-context-refusals](../plugin-rest-context-refusals/SPEC.md)). It
never interprets the attribution name as a tenant. All-access route permission
alone does not establish a whole-index grant; the SDK does not provide
end-to-end selector propagation through host callbacks.

## Risks

Each new filtered read must pass the same action its route authorizes. The hook
requires that input explicitly so callers cannot accidentally inherit search's
scope. Correcting action-specific restrictions can turn previously accepted
requests into 403 or not-found; no opt-out can preserve the unsafe behavior.


## Intentional refusals

The reader's field/term statistics and scoring explanations use an unfiltered
shard searcher. Computing a separate filtered corpus for each security scope is
not implemented and would require a bounded cost/memory design. Rather than
return statistics about documents outside DLS, explain is 403 when DLS applies;
term vectors require a stored document and both `field_statistics=false` and
`term_statistics=false`, otherwise 403. Artificial documents are refused under
DLS. A multi term-vector item gets its own typed error. These are explicit
capability limits, not stock parity claims. Normal unrestricted APIs retain their
statistics and artificial-document behavior.
