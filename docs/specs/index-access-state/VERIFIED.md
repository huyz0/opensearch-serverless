# Named index access verification

- AC-1: `access_state_blocks_and_retries` exercises every supported block. `access_state_rejects_expansion_and_unsupported_inputs` checks selector, body, alias and settings refusals.
- AC-2: `access_state_preserves_independent_blocks` checks version, repeated transitions and manual changes during closure. `access_state_closed_rejects_fresh_reader_opens` covers reader enforcement.
- AC-3: `access_state_requires_all_access` checks the authorization table. `access_state_preserves_independent_blocks` meters the emulator including repeated requests. `access_state_refuses_during_snapshot_restore` checks 409 and no PUT. The route passes one attempt to the generation-checked update.
- AC-4: `access_state_reports_closed_metadata_and_cat` and `access_state_resolve_filters_patterns_but_honors_explicit_names` check persisted projections. See [visibility and remaining work](../../core-access-plan.md).

The three new HTTP tests failed before registration. Run the node server, cluster_state and resolve_index tests with reader, writer and coordinator enabled and the reader library tests with filter `access_state`. Meter counts are emulator results. They do not establish a maximum propagation delay.
