# Plugin REST context refusals: evidence

Fixed focused execution passed on publication preparation `e5c591e6` (before
its final publication rebase). The assertions are:

- AC-1: `selected_plugin_requests_cannot_combine_tenant_and_index_snapshots` uses real authentication, route authorization, the plugin REST handler and whole-index host search guard. Supported local management APIs remove the tenant grant before removing a conflicting hidden-field role. It asserts both complete-policy outcomes, typed 501 before callback/backend execution and a successful no-header request under the new policy.
- AC-2: `a_selected_tenant_is_refused_before_a_plugin_body_is_read` covers empty selection, case-insensitive names and repeated headers with Security disabled, including a body over the point ceiling. This checks the plugin handler boundary; the HTTP edge may still perform its existing bounded drain. The secured fixture checks authentication, malformed-header and membership ordering.
- AC-3: `selected_plugin_requests_cannot_combine_tenant_and_index_snapshots` and `a_token_plugin_call_cannot_be_reinterpreted_as_a_new_stored_user` assert an exact zero warm request/read/write tuple after supported policy updates. Both fixed server cases passed their exact post-update zero-request/read/write-byte assertions.
- AC-4: `a_token_plugin_call_cannot_be_reinterpreted_as_a_new_stored_user` uses explicitly synthetic typed token admission, the real route authorizer, supported local management updates and the actual plugin/NodeSearch/WholeIndexGuard path. It removes token grants before creating a same-named stored identity, requires typed 501 with no callback/backend execution and zero warm requests/read/write bytes, and checks successful basic-authentication stored access under the current policy. `a_token_with_empty_backend_roles_is_also_refused_before_the_sdk` checks the empty-role boundary. These fixtures do not verify token cryptography.

## Negative regression evidence

All four regressions ran against main `5dc1ac4a` with only the tests applied.
The two secured server cases failed at the intended terminal 200-versus-501
assertion after the supported policy transition. The empty-token-role case
returned 201 instead of 501, and the body-priority case returned 413 instead of
501. Both focused commands exited 100: four tests, zero passed, four intended
failures. Logs are retained under `focused/plugin-context-negative-server` and
`focused/plugin-context-negative-it` in the delivery evidence.

## Fixed validation

`cargo llvm-cov nextest --no-report --no-fail-fast --test-threads 4 -p oss-node --all-features --test server -E 'test(security_plugin_tenant)'`
passed both secured server cases. The equivalent `--test it -E 'test(plugin_routes)'`
passed all ten plugin-route cases. These runs verified typed HTTP refusals,
no callback/backend execution, unchanged positive cases and exactly zero
additional post-update warm requests/read bytes/written bytes. No test retry
was used for these focused runs. They are not a workspace coverage result.

The delivery PR records the rebased exact-head full gate, hosted CI and review
qualification. No stock differential recording or new audit parity is claimed.
