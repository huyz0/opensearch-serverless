# Writable branches over a sealed prefix

- AC-1: `branch_ten_million_indices` and `fork_checks_the_seal_once_and_drop_never_reuses_a_name`.
- AC-2: `branch_inheritance_and_cleanup_are_scoped`, `cluster_branch_advances_the_current_bucket_stripe_independently`, `ranged_reads_share_bytes_without_exposing_parent_runtime_state` and `branch_cluster_and_single_index_support_independent_writes`.
- AC-3: `inherited_register_first_cas_is_exclusive_and_a_whiteout_survives_restart`, `branch_raw_reads_and_deletes_respect_masks` and `invalid_mounts_and_registers_fail_closed`.
- AC-4: `normal_branch_writes_add_no_request_of_any_kind`, `branch_writer_bulk_and_publication_match_direct_request_counts` and `branch_publication_after_cache_eviction_matches_direct`.
- AC-5: `branch_cluster_and_single_index_support_independent_writes`.
- AC-6: `paged_descriptor_listing_merges_overrides_masks_and_index_scope`.
- AC-7: `branch_cluster_and_single_index_support_independent_writes`, `branch_inheritance_and_cleanup_are_scoped` and `fork_checks_the_seal_once_and_drop_never_reuses_a_name`.

Run the capacity test explicitly with
`cargo test --locked -p oss-blob --features emulator --test emulator branch::branch_ten_million_indices --release -- --ignored --exact`.
The in-process emulator holds ten million synthetic descriptor-shaped
objects. Each storage fork and open took three requests including a seal
HEAD. No LIST occurred in the capacity test. Index selection in the node
command adds a descriptor GET. The mount-time pack check is tested separately.

The synthetic steady-state workload counted 128 PUTs and zero other
operations in each arm. The writer role test compares the operation vector
for four additional write and publish batches after a first publication.
The filesystem HTTP test exercises a separate, small deployment.
These results do not measure production latency, a ten-million-index
search workload, an online cut or crash recovery on an undrained source.
