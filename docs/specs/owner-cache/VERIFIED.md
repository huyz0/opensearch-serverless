# Verified

Emulator and one machine, so any timing is provisional.

- AC-1: `a_cached_owner_equals_the_placement_over_the_live_writers` in crates/node/tests/roles/owner_cache.rs
- AC-2: `a_second_lookup_in_one_view_is_not_computed_again` in crates/node/src/cluster_owner/owner_cache.rs
- AC-3: `a_new_view_that_changes_the_owner_is_seen_by_the_next_lookup` in crates/node/tests/roles/owner_cache.rs
- AC-4: `a_departed_process_takes_effect_at_once_and_the_cache_fills_again_after` in crates/node/tests/roles/owner_cache.rs
- AC-5: `no_lock_holds_more_than_its_bound` in crates/node/src/cluster_owner/owner_cache.rs
- AC-6: `quiet_is_false_only_while_an_unexpired_entry_is_held` in crates/node/src/departed.rs
- AC-7: NOT-RUN: clearing on a not-owner refusal is a defence with no observable difference over one view, since the same inputs give the same owner; no test drives it

Measured before the change, release build, one thread: `placement::owner` costs 7.96 us at 100 members, 26.3 us at 300 and 79.1 us at 1,000. Not measured: a cache hit, and the uncached path after the `Departed::is` change; both need a release run of the node. Not run locally: gate.sh, coverage, mutation sweep.
