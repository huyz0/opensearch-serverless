# Live branch evidence

- AC-1: `live_cuts_preserve_overwrites_deletes_and_independent_cas` opens independent clients over shared storage and remounts both scopes.
- AC-2: `live_writes_cost_one_put_and_fork_never_waits_for_the_upload` creates a branch during a streamed upload. `live_validation_uses_captured_descriptor_and_fails_closed` changes a descriptor during validation.
- AC-3: `branch_live_source_keeps_serving_both_scopes` uses HTTP nodes with an FS test store, staging and overlays disabled. `live_racing_publishers_have_one_winner_and_reclaim_the_other_upload` exercises competing clients.
- AC-4: `branch_writer_bulk_and_publication_match_direct_request_counts` compares four warmed writer batches by operation type. This excludes cache misses, competing publications and GC.
- AC-5: `live_collection_fences_stalled_fork_and_stale_writer`, `live_gc_revisits_pins_in_pages` and `live_scoped_cut_releases_unrelated_payloads_and_keeps_paths` exercise collection and retention.
- AC-6: `live_ten_million_indices` writes ten million distinct descriptor registers in ascending order, reopens the store, forks both scopes and checks the first, middle and last keys.
- AC-7: `two_hosts_publish_shards_and_packs_without_shared_requests` checks separate journals. `separate_http_clients_publish_then_take_over_the_same_journal` checks conditional writes over HTTP and fences a late writer.
- AC-8: `fork_retries_a_mixed_cut_then_gc_respects_both_journals` forces publication between samples. `merged_pages_are_ordered_and_roster_is_mandatory` checks pagination. `branch_live_separate_writer_journals_serve_both_scopes` exercises the CLI and serving nodes.
- AC-9: `branch_dynamic_membership_moves_only_the_joiners_partitions_and_fences_stale_writes` changes a held lease view in the production router. `partitioned_announcement_tracks_the_publication_owner` checks subscription destinations. `branch_join_moves_a_busy_shard_by_its_partition_and_preserves_documents` verifies a cold handoff to a joining writer using partitioned placement.
- AC-10: `dynamic_partitions_move_without_provisioning_or_a_warmup_scan` checks node packs and a cold handoff. `branch_dynamic_ten_million` measures ordered publications with a simulated writer fleet.

- AC-11: `thousands_of_journals_share_fork_discovery` counts independent publications, batched LISTs and restart reads. `wide_ten_million` measures both forks after a cold open. `wide_fork_retries_when_a_group_changes_between_sweeps` inserts a publication between pages. `wide_collector_rotates_past_busy_journals_and_preserves_pins` exercises the GC cursor.

- AC-12: `publishers_keep_moving_between_every_group_of_a_single_sweep` advances both journals on each of 32 LISTs. `a_missing_post_pivot_slot_or_reply_cannot_hide_a_publication`, `a_mark_while_an_upload_is_pending_never_claims_it_as_post_pivot`, `abandoned_sample_never_blocks_and_a_stale_mark_is_rejected` and `collection_fences_a_coordinated_index_cut` exercise rejection and recovery. `branch_checkpoint_proves_the_first_new_slot_over_two_signed_connections` uses two loopback transport servers with separate memberships. `branch_live_wide_serves_both_scopes` exercises the CLI via a signed seed.
- AC-13: `an_unordered_gap_is_rejected_without_delaying_writes` verifies conflict on uncertain ordering. `fully_proven_groups_need_no_list_even_after_a_peer_restart` and `a_hot_group_probes_only_the_unresolved_successor` check validation costs. `abandoned_sample_never_blocks_and_a_stale_mark_is_rejected` reproduced the old two-second hold before the fix.

- AC-14: `logical_cluster_finishes_with_publication_on_every_page` advances the source on each of 64 pages. `logical_index_includes_the_gap_and_rebases_over_gc` spans both sides of the timestamp, runs GC and reopens the child. `expired_reservation_fences_the_delayed_finalizer`, `late_create_cannot_move_a_completed_logical_cut`, `changed_control_forces_a_fresh_lower_bound_on_peer_loss` and `descriptor_failure_releases_reservation` exercise recovery. `branch_live_logical_serves_both_scopes` uses the CLI and signed transport.

- AC-15: `inverted_durable_timestamps_cannot_reverse_a_cross_host_dependency` injects opposing timestamp extremes with valid header checksums. `global_branch_keeps_causal_predecessors_during_churn` tests overwrites across the decision and restart after GC. `missing_attempt_or_unseen_host_cannot_hide_a_dependency` rejects missing proofs. `seed_loss_releases_observers_and_gc_reservation` and `unreachable_seed_is_not_retried_on_every_write` exercise failures. `branch_global_orders_two_signed_connections` uses two loopback servers. `delayed_arm_cannot_include_a_write_while_excluding_its_dependency` exposed an orphaned dependent write before window binding and now requires a conflict with no mounted child.
- AC-16: `durable_retry_keeps_the_first_checkpoint`, `durable_failed_capture_is_recovered_without_changing_scope` and `lost_mount_reply_and_remote_recovery_hints` exercise replay, retry discovery and fairness. `status_skips_cold_journal_discovery` counts one request for a cold status page.
- AC-17: Partial. `retiring_protects_shared_data_until_the_last_mount_drains`, `status_pages_and_drain_fence_a_running_read` and `scheduled_expiration_refuses_cached_work_and_drains_a_live_mount` verify retention and orderly draining. The emulator test `closed_mount_waits_a_full_grant_plus_the_deployment_bound_after_restart` verifies opt-in forced release after 16 seconds, disabled release, restart and zero requests during the wait. The deployment must independently bound pauses and storage effects.
- AC-18: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: Partial. `branch_source_revocation_interrupts_a_waiting_gateway` verifies the live source permission check and coordinated interruption of two direct HTTP requests. Other protocols and physical hosts remain unqualified.
- AC-19: Partial. `logical_ten_million` and `branch_loopback_latency` provide the emulator results below. Production latency and fleet qualification remain open.

```sh
cargo test --release --locked -p oss-blob --features emulator --test emulator live::logical::logical_ten_million -- --ignored --exact --nocapture
cargo test --release --locked -p oss-blob --features emulator --test emulator live::wide::wide_ten_million -- --ignored --exact --nocapture
cargo test --release --locked -p oss-blob --features emulator --test emulator live::writers::branch_dynamic_ten_million -- --ignored --exact --nocapture
cargo test --release --locked -p oss-blob --features emulator --test emulator live::live_ten_million_indices -- --ignored --exact --nocapture
cargo test --release --locked -p oss-blob --features emulator --test emulator live::writers::ten_million_two_hosts -- --ignored --exact --nocapture
```

`branch_wide_routes_to_thousands_of_writers` placed 4,096 journals on
1,911 distinct owners from a simulated view of 2,048 ingest leases.
`branch_live_wide_serves_both_scopes` exercised the provisioning CLI
and both writable branches over HTTP with a filesystem store.

In the wide layout, 4,096 distinct shard publications used exactly
4,096 conditional PUTs and the first cluster fork took 64 LISTs plus
the control read and swap. A skew test with one 24,020-slot journal
and one nine-slot journal took 378 requests after open.

The global cut in `logical_ten_million` used three control requests
after open and 8,192 requests for 4,096 publications on each side of
the decision. One process split real journal evidence into 2,048
two-entry reports. This exercises receipt aggregation. It does not
measure a 2,048-host network or seed throughput.

The logical release emulator test wrote 10 million descriptors in
10 million requests. Cold open took 551 requests. The peer-assisted
cluster fork after open used three control requests with 4,096 further
publications in 4,096 requests. One client supplied evidence split into
2,048 reports. The unassisted index fork used 1,119 requests. These
counts exclude transport, discovery of membership, GC and retries.
Physical fleet latency and clock skew remain unmeasured.

The wide release emulator test wrote 10 million ascending tiny descriptors
through one client in 10 million requests. Depths ranged from 2,273 to
2,642. A cold open took 551 requests. The cluster fork after open used
1,100 LISTs plus a control read and swap. The middle-index fork used
1,117 requests. The peer-assisted cluster cut used 467 LISTs, 26 HEADs,
one control read and one control swap. The 1,024 ongoing publications
used 1,024 requests. With receipts for all 4,096 journals the fork used
only the two control requests alongside 4,096 publication requests.
The test splits one client's evidence into 2,048 two-entry reports.
It measures in-process aggregation and storage requests. It excludes
peer discovery, transport setup, GC and retries. It does not measure
physical fleet latency or 10 million concurrent writes.

The dynamic emulator test routed ascending names through one writer
for two million descriptors, three for four million, then two for four
million. The ten million creates used ten million requests. The test
explicitly warmed one lookup per partition after each change, costing
256 additional requests in total. Startup and GC are excluded. After
open, the cluster fork took 129 requests and the middle-index fork 151.
This simulates membership using three store clients in one process.
Separate tests exercise the node router and cold takeover. This run
does not measure simultaneous autoscaling across real hosts, random
cache misses, or a fork during sustained writes.

`independent_s3_clients_reopen_and_branch_over_http` uses separate S3 clients
against the loopback emulator. The warm manifest swap used one request.
`stale_writer_pays_for_one_rebase_then_returns_to_one_put` measured five
requests when another host took the next slot, then one on the next write.
Competing hosts pay for failed attempts even on unrelated indices.

`persistent_churn_conflicts_without_leaving_a_partial_pin` forces all
eight fork attempts to collide. `gc_shares_a_full_page_and_open_rejects_lost_pinned_slots`
checks collection progress for a quiet writer behind a busy one.

In the legacy writers-v1 layout two independent clients with aligned rendezvous placement wrote ten
million sorted descriptors in parallel using ten million requests after
open. The cold cluster fork used 5 requests and the middle-index fork
used 33. This measures a stable two-writer roster and an uncontended
fork after publication. GC, warmup, and retries are excluded.

On the single-journal emulator the cluster fork used 3 requests after open
and the single-index fork used 31 for the chosen middle descriptor.
These are provisional results for tiny values. No production S3, physical
multi-host throughput, full-text corpus or host-loss test was run.

## Recoverable logical branches, partial evidence

On Windows the oss-blob emulator target passed 119 tests with 6 ignored.
The 49 persisted-setting tests passed. The default lookup preserves
absence for hand-back while a stored false explicitly opts out.
The lifecycle tests exercise a retry with a preserved checkpoint, a
transient failure before checkpoint creation, scope conflicts, two live
mounts, scheduled expiration, restart, a lost mount response, fair retry
order, status pagination and a held read racing retirement. The early
purge and lost mount response tests both failed before their fixes.
The HTTP writer test rejects buffered output after the availability
check fails. Nine node role tests selected by branch_ passed, including
both scopes on a global fork. The latency probe ran separately.

The release logical_ten_million emulator rerun after the gateway changes completed in 143.46 seconds.
It used 10,000,000 requests for 10,000,000 warm publications. A cold open
used 551 requests. Recoverable cluster capture after opening used three
and a repeat used one. The unassisted scoped fork used 1,119. The global
capture used three while the 8,192 concurrent test publications each used
one. The 2,048 reports are simulated in a single process.

The ignored branch_loopback_latency probe used the HTTP S3 emulator,
debug binaries, one node and 128 serial samples per case. Each iteration
overwrites one document with refresh and searches the same index. The
host was shared with other build work.

| Source | Write and refresh p99 (ms) | Search p99 (ms) |
| --- | ---: | ---: |
| Direct | 211.598 | 27.530 |
| Logical without a pin | 184.792 | 13.260 |
| Logical with a recoverable cluster pin | 191.331 | 11.828 |

This sample cannot establish a performance improvement or release SLO.
It excludes capture and retirement load, network partitions and actual
fleet traffic. AC-17 requires an externally enforced bound on outstanding
work to reclaim a lost session. Without it the pin remains. The authorization tests below use a separate
source access register.
AC-19 requires multi-host evidence and a green full gate before release.

## Earlier workspace qualification

The full Linux gate stopped in coverage at the persisted hand-back
default comparison. After fixing the lookup, the comparison passed
in the all-feature run. Linux Clippy passed for the all-feature node
library. Windows Clippy with writer and coordinator stopped at the
unused Unix helper mount_of. Formatting passed for the edited crates.

The extension_modules counter test failed under concurrent execution.
All 13 active cases passed serially. A workspace coverage rerun with
that binary serialized and fail-fast disabled had four failing targets.
Each failing case passed alone in its instrumented binary.

| Target | Failing case |
| --- | --- |
| oss-node commit_cost | the_commit_switches_cost_no_more_than_the_defaults |
| oss-node it | script_fields::what_is_not_served_is_refused |
| oss-node server | script_route::script_discovery_reports_the_enabled_languages_and_context_methods |
| oss-reader segment_slices | split_aggregations_equal_unsplit_ones |

The commit test measured default and logged p99 of 292.393 and
312.886 ms together, then 257.199 and 257.526 ms in isolation.
The combined instrumented profiles reported 95.02% workspace line
coverage (12,898 missed of 258,892). Individual coverage was lower
for lifetime.rs (89.43%), recovery.rs (93.79%) and node boot/branch.rs
(60.97%). Profiles include retries. That run did not pass the full gate.

## Direct gateway qualification

- AC-20: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `branch_source_revocation_interrupts_a_waiting_gateway` creates a stored source reader, confirms no initial branch access, permits reads, denies ungranted writes, then edits the child with an explicit write grant. The test also verifies a source document filter, denial of restricted writes and removal of the branch grant.
- AC-21: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `branch_source_revocation_interrupts_a_waiting_gateway` runs a source and two independently booted HTTP gateways on one host against a shared filesystem. Both a cluster branch and a single-index branch block on a request body after 100 Continue. An update to the source role mapping completes, both sockets close and new requests are refused.
- `gateway_fence_waits_for_every_registered_request` exercises two independent catalog clients, restart during revocation, concurrent changes and the last acknowledgement.
- `gateway_recovers_ambiguous_changes_and_keeps_timed_out_revocations_closed` exercises lost PUT responses, conflicting updates and delayed release.
- `gateway_budget_precedes_storage_and_source_publications_stay_independent` verifies refusal before storage when one byte short, no leaked reservation, one request for a warm source publication during a grant, and two requests for an uncontended release.

The tests use local emulation. They do not establish a fleet cancellation
deadline, recovery of a permanently lost request, protocol bridge safety
or production performance. A live handler must release its ticket before
a permission update can complete. Policy timeouts never prove process death.

## Full gate after gateway integration

On 15 December 2026 the unmodified `bash scripts/gate.sh` completed
with exit 0 in 4,282 seconds on Ubuntu 26.04 under WSL. The build used
four Cargo jobs and zero debug info for dev and test profiles. With
cargo-nextest 0.9.152 installed, the repository coverage script ran tests
in separate processes. All 11,454 selected tests passed and 143 were
skipped. The earlier failing targets passed. The report counted 12,950
missed lines out of 259,479 for 95.01% workspace line coverage.
Access register coverage was 95.71% and node gateway coverage was 88.21%.
Formatting, both Clippy profiles, role builds, tree checks, crate map and
rustdoc all passed. No threshold or test selection rule was changed.
The ten-million publication probe ran separately in release mode.

Production fleet qualification is outstanding. The gate does not verify
distinct physical hosts, operation under a real network partition, or
the throughput of the serialized gateway register under production load.

## Shared registrations and transport cancellation

- AC-22: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `gateway_coalesces_overlap_without_sharing_permissions` measures one GET for overlapping inline admission and nonfinal release. Four injected PUT failures exercise automatic release retry. `gateway_grants_extend_beyond_one_page` grants 300 long identities, measures three requests for initial overflow admission and revokes during a live operation.
- AC-23: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `branch_source_revocation_interrupts_a_waiting_gateway` checks separate token authorization, deletion and subsequent denial. `closing_output_cancels_both_tls_drivers_and_releases_their_guards` checks TLS HTTP/1.1 and HTTP/2 cancellation with a test output gate. The node test also holds a TLS HTTP/1.1 request open alongside both direct requests during source revocation and checks all three streams close. After source restart, deletion and recreation of the index under its original name both leave the branch inaccessible.
- AC-24: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `gateway_processes_acknowledge_independently` starts two OS processes with separate HTTP S3 clients, each holding 32 requests. The parent delays one acknowledgement and checks admission remains closed until both finish. The transient PUT outage is injected separately. All processes ran on one machine. Physical partitions and fleet throughput remain unmeasured.

`gateway_stalled_admission_does_not_extend_the_drain` holds an admission
GET across revocation and confirms that dropping the final active permit
reopens the barrier while that GET is still blocked. The two-process test
also measures two GETs for `access-status` and reports one registration
remaining. `buffered_outputs_keep_the_earliest_token_deadline` checks
deadline propagation and reuse of capacity after 300 sequential guards.

`branch_administration_rejects_ambiguous_commands` exercises invalid grants,
malformed commands, expiry and refusal of a managed h2c frontend.
`branch_catalog_bindings_and_offline_commands_are_distinct` covers invalid
catalog bindings and unsupported operations on a fixed writer catalog.

## Full gate with shared registration, TLS and recovery

On 15 December 2026 `bash scripts/gate.sh` exited 0 in 3,468 seconds
on Ubuntu under WSL. All 11,463 selected tests passed, 143 were skipped.
The workspace report counted 12,930 missed lines out of 259,822 for
95.02% line coverage. The threshold and selection rules were unchanged.
`retry_unavailable_branch_peers_without_downgrading_the_cut` preserved
five pending global requests across restart with an unavailable seed,
verified a dry run made zero requests and checked a failed collection
scheduled another pass.

The source UUID replacement test drains the original writer before
restarting the source. A separate development run that deleted the
index and wrote to a replacement in the same process denied branch
access correctly but reported one busy shard on retirement. Clean
shutdown in that sequence remains unverified. Multi-host throughput,
network partitions and permanent gateway loss remain release risks.

## Gateway and retirement risk follow-up

- AC-25: `warm_recreate_retires_the_current_writer_without_releasing_a_replacement` reproduced one busy shard before the fix. It now retires with one returned head, no busy or unfinished work, and verifies the replacement document after restart. `delayed_fill_cannot_restore_a_locally_deleted_descriptor` and `deletion_discards_a_positive_confirmation_still_in_flight` cover delayed cache fills and writer confirmation.
- AC-26: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `buffered_outputs_keep_the_earliest_token_deadline` checks isolation between ports and zero idle registration reads. `idle_connections_leave_capacity_for_requests` checks separate 256-entry limits and reuse.
- AC-27: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `gateway_capacity_leaves_space_to_revoke_and_rejoin` fills an emulator register with 6,000 registrations, grows across pages and reopens after revocation. `simultaneous_checks_share_only_the_next_read` measures two GETs for 17 overlapping checks. This is a capacity test with independent handles, not a concurrent fleet benchmark.
- AC-28: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `gateway_processes_acknowledge_independently` cuts the loopback S3 connection, verifies failed admission and output checks, then waits for OS process exit without cleanup. The parent verifies fail-closed drain, rejection of stale and repeated recovery, preservation of revoked access and two calls to finish an observed drain after opening the marker. Real fleet fencing is the operator's responsibility.

On 15 December 2026 the full `bash scripts/gate.sh` run on the dirty
`codex/gc-checkpoint-repair` worktree at 63742def0 exited 0 in 4,286
seconds. Ubuntu under WSL used four build jobs and debug info disabled
for dev and test. All 11,469 selected tests passed and 143 were skipped.
There were 12,956 missed lines out of 260,058 for 95.02% workspace line
coverage. No gate or threshold changed. The warm writer regression
above resolves the earlier same-process shutdown failure.

The disconnected storage test uses a loopback endpoint on one machine.
It exercises connection loss and process exit. It cannot establish
physical multi-host throughput, asymmetric partition behavior, or an
upper bound on cancellation time when storage stalls. Loss of both writer and supervisor
still requires investigation. The offline procedure only
applies to a draining registration set.


- AC-29: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `gateway_capacity_leaves_space_to_revoke_and_rejoin` stopped at 2,557 tickets before paging and passes with all 6,000 after paging. These are independent emulator handles on one host. `paged_join_rechecks_after_a_drain_overtakes_its_put` holds a registration PUT across a full policy change and verifies the revoked grant cannot return.
- AC-30: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `supervised_process_exit_reclaims_only_the_dead_owner` exits real children without destructors over loopback S3 and verifies survivor protection, purge and exclusive recovery. `recovery_orders_a_delayed_policy_cas_before_reopening` exercises an interrupted publication, storage outage and stale CAS. `supervised_publication_and_paged_retirement_preserve_other_hosts` verifies scoped cleanup and one request for a warm source publication. `supervisor_cli_forwards_only_grants_and_propagates_failure` runs the node binary against the loopback emulator, grants and revokes overflow access and checks child failures.

The 15 December 2026 Linux workspace gate with paging and supervision
exited 0 in 2,562 seconds on the same worktree. All 11,474 selected tests
passed and 143 were skipped. Coverage measured 95.01% with 12,993 missed
lines out of 260,600. These tests cover local processes and emulated S3.
They do not simulate the simultaneous loss of the child and its parent.

- AC-31: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `reboot_reaps_only_the_previous_kernel_and_resumes_after_failure` exercises a simulated kernel change, two same-boot children, an unrelated survivor, a failed cleanup PUT and a mount retired before reboot. `racing_reboot_helpers_converge_and_late_cleanup_cannot_reap_a_replacement` delays one helper across replacement admission.
- AC-32: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `termination_requires_evidence_and_recovers_a_pending_policy` checks absent, incorrect deployment and malformed evidence, pending policy replay and permanent retirement. `termination_without_receipt_is_read_only_and_bounded` checks two requests on an open access handle. Platform termination and permission enforcement are deployment responsibilities.

The Linux host recovery gate on 15 December 2026 exited 0 in 3,052 seconds.
All 11,478 selected tests passed, 143 were skipped and line coverage was
95.01% (12,999 missed out of 260,667). The CLI test ran the Linux boot ID
path against loopback S3, rejected an absent receipt, handled duplicate
delivery and refused re-enrollment. Kernel transitions were simulated.
No real machine reboot, provider event delivery or cloud IAM was tested.

- AC-33: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `peer_completes_a_grant_while_its_original_writer_is_paused` failed before peer completion. It delays the grant PUT across a competing completion and revocation. `lost_revoke_ack_is_recoverable_without_forgiving_an_emitter` loses both root and grant acknowledgements, retains the active output ticket and checks six requests on an uncontended overflow grant.

For AC-33 the standard gate passed its checks through rustdoc but did
not complete cleanly. The first run exceeded the commit-cost p99 limit.
The second passed that test but two server tests timed out. Both passed
together when rerun directly. Another coverage run saw an idle-shard
test return 503. The full Linux coverage stage with --no-fail-fast and
--retries 1 passed 11,480 tests with 143 skipped and 95.02% line coverage.
Three server tests passed on retry (two native ANN tests and a peer view
test). The p99 result varied across separate runs. No stable latency
claim follows from these emulator measurements.

- AC-34: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `peer_fences_a_paused_source_before_the_late_intent_can_land`,
  `peer_replays_recorded_policy_and_fences_late_target_and_cleanup`,
  `peer_resumes_a_lost_takeover_without_releasing_live_gateways`,
  `future_policy_generations_never_become_pending` and
  `peer_takeover_without_pending_writes_is_bounded` passed on the emulator.
  `supervised_publication_and_paged_retirement_preserve_other_hosts`
  measured one store request for an ordinary index publication.
  `a_writer_that_died_before_the_root_is_caught_by_the_max_age` also
  checks immediate invalidation after a deletion with no root change.
  The CLI gateway suite passed five tests. The live emulator suite
  passed 76 with five ignored.

The first full Linux gate stopped at the commit-cost p99 comparison
(274.74 ms staging, 260.59 ms baseline). The unchanged `scripts/gate.sh`
passed on the temporary Linux copy with `NEXTEST_RETRIES=1`. It ran
11,485 tests with 143 skipped and 95.01% line coverage. Five tests
needed a second attempt (Kubernetes membership, held readers, ISM,
join and HTTP/3 cost). This does not establish stable production
latency or a 10-million-index load result.

## Pre-PR verification after refreshing main

The first coverage run after integrating main measured 94.97%. New
tests exercise expired grants, resumed cleanup, invalid recovery records,
concurrent offline fencing and command retries. Embedded callers and
the CLI now share a single command parser.

`a_gateway_helping_a_writer_must_reserve_the_redo_buffers` failed
before the recovery path charged the gateway budget. With one byte
less than two redo buffers available, the gateway now leaves the
source in recovery. Releasing the reservation allows another admission
to finish. `delayed_helper_cannot_seal_a_replacement_recovery` checks
that a stale helper cannot clear the next writer's recorded policy.
`takeover_waits_for_both_quiet_periods` checks both age boundaries and
eight requests including status and target confirmation.

On a Linux build copy based on 3ad595934, `scripts/gate.sh` with `NEXTEST_RETRIES=1` exited 0 in 2,000 seconds. All 11,610 selected tests passed, 145 were skipped and line coverage was 95.03%. The held-reader crash recovery test passed on retry. The commit-cost latency check passed on its first attempt.

`scripts/mutants.sh -- --list` identified 2,864 mutations across the diff. The focused `cargo mutants` run on takeover.rs caught all 19 compilable mutations. Another 19 could not compile. The full mutation suite was not run.

- AC-35: `logical_source_full_cycle_cost` measured 27 emulator calls with gateway admission, and 20 once ADR 0216 removed the gateway. The eight-publication GC step fell from 49 calls to ten. `a_remote_pin_survives_in_flight_background_compaction` races a remote pin against the replacement PUT. `an_abandoned_remote_suffix_is_found_by_manual_gc_restart_or_periodic_discovery` verifies all three discovery paths. `cached_source_metadata_still_checks_for_remote_changes` covers updates, deletion and a newly published manifest.
- AC-36: `a_deferred_mount_preserves_the_cut_during_remote_publication_and_collection` measured two GETs to open and mount. `global_peer_sample_bounds_a_skewed_group_with_verified_heads` measured 32 LISTs and two HEADs instead of 33 LISTs, then rejected an unreported concurrent publication.
- AC-37: Withdrawn by ADR 0216; NOT-RUN: the branch gateway it verified is removed. Former evidence: `independent_gateways_share_a_new_read_on_the_relay` joins twelve simultaneous polls behind an in-flight GET and checks exactly two reads including that initial GET. `a_relay_cannot_reuse_an_old_verdict_or_clear_a_registration` rejects replay, malformed and late replies across a fence. `overlapping_joins_and_output_checks_observe_a_racing_revoke` closes admission while reads are queued.

- AC-38: `recent_pack_ranges_use_one_request_and_observe_remote_deletion` reduced a warm pack read from HEAD plus GET to one HEAD. `a_reader_reuses_pack_bytes_from_the_journal_header_get` cut two reads on another handle from three GETs to one and races a colliding write against an active sink. `a_hot_descriptor_stays_warm_across_busy_manifest_publications` checks 16 updates and reads with 16 PUTs and 16 HEADs.
- AC-39: `small_receipts_survive_pins_restart_and_stale_creates` reproduced seven replacements on the standard layout. With retention the same eight updates use eight publication PUTs and one GC control GET and PUT. `retained_layout_cold_gc_keeps_only_eligible_registers` checks cold collection across all three eligible register types and normal reclamation of a small data pack and descriptor.

- AC-40: `reclamation_is_durable_after_a_lost_ack_and_never_reopens_a_slot` loses the reply at each of four writes and recovers through a new handle. `conversion_protects_scoped_and_global_pins_until_retirement` checks both pin types. `delayed_publication_cannot_land_in_a_reclaimed_slot` suspends a real conditional create through cleanup. `stale_retaining_collector_cannot_skip_work_after_conversion` rejects an old cursor CAS.
- AC-41: `a_background_batch_advances_two_thousand_publications_once` first observed a limit of 128, then advanced 2,048 publications with one GET and one PUT. `a_fully_pinned_pass_only_saves_the_cursor` fell from three requests to two. `cold_sweep_reads_a_hot_history_once_per_slot` fell from 1,023 to 512 range reads on 512 publications with 511 replacements and two control PUTs.
- AC-42: `warm_cas_and_exact_reclamation` counts two requests for two warm publications. `delayed_cas_loses_after_delete_and_a_lost_ack_is_not_replayed` checks the stale tag and lost acknowledgement. `versioned_journal_http_contract` exercises signed requests on loopback, including rejection of suspended versioning.
- AC-43: `a_fork_after_the_last_pin_check_reads_the_new_head` and `pending_cut_blocks_collection_even_across_a_host_restart` test both race orders. `deep_cold_cut_and_restart_recover_across_pages` removes 299 versions with zero PUTs. `manual_pass_reaches_the_tail_and_skips_insert_only_journals` and `interrupted_delete_restarts_from_version_history` cover recovery. The ignored release test `versioned_ten_million_indices` used 10,000,000 requests for 10,000,000 ordered descriptor creates, 8,205 for a quiescent cluster fork and no cold GC wakeup. Emulator counts exclude the initial open, retries and real network latency. `expired_reservation_must_displace_a_paused_finalizer` and `unrelated_publications_do_not_reset_orphan_age` reproduced stalled cleanup before the recovery CAS and exact version HEAD fixes.
- AC-44: `plain_cut_cannot_split_a_pack_from_its_dependent_manifest` first reproduced a missing pack with its manifest visible. It now reads both after reopen. `versioned_capture_retries_unproven_cross_journal_movement` rejects an ambiguous cut and verifies the recovered scoped branch. `logical_cluster_finishes_with_publication_on_every_page` retains its original request bound.

## Detached branch security (ADR 0216)

- AC-45: `forks_carry_security_at_the_cut_and_diverge` (blob, emulator) and `a_branch_carries_security_at_the_fork_and_then_diverges` (three booted HTTP nodes on one fs store: a stored user, role and mapping reach the child at the fork; a source revoke stays on the source; a child revoke stays on the child). The roles test fails with 401 on the child when the two `security/` lines are removed from `BranchStore::in_scope`. Sharded sets ride the same journal prefix; no test yet fills a set past 1000 names on a branch.
- AC-46: `a_legacy_source_journals_its_security_once_before_forking` (a writer holding a pre-copy generation is refused, a fresh read finds the fence), `an_interrupted_copy_converges_and_odd_keys_are_refused` (a rerun after one register moved picks up a later change), `a_branch_forked_before_security_was_journaled_is_refused`, `a_rerun_after_restart_sweeps_what_a_stale_node_created` (a later stale register is fenced, never written over the journal's) and `a_register_moved_into_the_branch_journal_is_no_marker` (the fence parses as neither a set marker nor a directory root). No test interleaves a writer between a pass's LIST and its copy; the pass loop that covers it is checked only by reading. The CLI path is exercised only on an already journaled source, by `a_branch_carries_security_at_the_fork_and_then_diverges`.
- AC-47: `a_source_with_gateway_era_registrations_refuses_to_open` (a grant alone boots, a stranded registration refuses), `a_managed_child_without_security_serves_only_a_local_test` and `branch_administration_rejects_ambiguous_commands` (a managed child boots with an h2c edge listener). The admission cost is NOT-RUN as a counted test: the child's security path is the ordinary cluster path with no branch code in it.
- AC-48: `a_branch_carries_security_at_the_fork_and_then_diverges` (a source API token gets 401 on the branch, a branch token 200 there and 401 on the source; fails with 200 when the deployment check in the API token admission is removed), `an_on_behalf_of_token_admits_only_on_the_deployment_that_minted_it` and `a_stored_token_keeps_the_deployment_that_issued_it`.
