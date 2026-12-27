# Verified: settling the write-log epochs a serverless node's earlier process left

- AC-1: `a_published_epoch_goes_without_a_take_though_the_earlier_process_holds_the_head` (`cargo test -p oss-node --all-features --test inherited_epochs`: 6 passed), seen red with the head checked before the commit (the quorum coverage's judgment) and with no lease write after the forget.
- AC-2: `an_unpublished_record_is_taken_then_its_epoch_goes_once_published`, seen red with the head checked before the commit.
- AC-3: `a_failed_delete_keeps_the_epoch_named_for_the_next_try`, seen red with a failed delete ignored.
- AC-4: `a_newer_process_of_the_id_leaves_the_epochs_to_itself`, seen red with the lease check removed and with it after the takes.
- AC-5: `a_dry_run_leaves_the_inherited_epochs_alone`, seen red with the cover run on dry runs.
- AC-6: `published_epochs_lose_their_slots_then_leave_the_lease` and `a_departed_members_published_log_is_forgotten_then_deleted` (`cargo test -p oss-node --all-features --lib -- log_upkeep writers::tests::departed`).
- AC-7: `a_shard_another_node_took_over_settles_the_epoch_without_a_take`.
