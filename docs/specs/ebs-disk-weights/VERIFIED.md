# Verified: disk-aware holder placement

Part a: the disk class, the watermarks and the lease field. Each planted fault named was put in, seen to fail the tests named, and taken out.

- AC-1: `watermarks_read_as_stock_reads_them` and `a_value_or_combination_stock_refuses_is_refused` in crates/node/src/disk_class_tests.rs. `the_stock_disk_watermarks_are_checked_together_and_not_warned_on` in crates/node/tests/cluster_routes/stock_keys.rs (400 for a bad value, for an order against the defaults, and for kinds mixed with the register's; the four keys stored with no warning). Red with the high-to-flood order left unchecked, with byte marks left unchecked, with the update's merged check taken out, and with the single-key refusal taken out.
- AC-2: `the_raw_class_is_the_worst_of_the_filesystem_and_the_pins`, `a_class_worsens_at_once_and_improves_below_the_next_mark_down_twice` and `a_disk_swinging_around_the_high_mark_changes_class_once_it_is_high` in crates/node/src/disk_class_tests.rs. `rereads_within_a_poll_do_not_count_twice_towards_an_improvement` in the same file. `disk_use_counts_pins_and_leaves_the_reader_cache_evictable` in crates/node/src/local_copy/tests/holder_runs.rs (a reader's copy is evictable, never pinned; pins count by extents and bytes; a release clears them). Red with pins not counted, with a class improving after one read, with a class improving one step at a time, with the cache counted as used space, with the poll gap ignored, with pinned bytes not updated on a pin or on a release, and with the cache's bytes counted as pinned.
- AC-3: `an_ok_disk_is_written_as_before`, `each_class_round_trips_before_copies_short_and_through_a_digest`, `an_unknown_value_reads_as_high_and_a_repeat_is_refused` and `copies_short_is_cut_before_the_disk_class` in crates/format/tests/node_lease_disk.rs. The existing lease fixture tests pass unchanged: `cargo test -p oss-format --test node_leases --test node_lease_copies`. Red with ok written, with an unknown number read as ok, with another shape read as ok, and with the field written after copies_short.
- AC-4: `a_holder_says_its_disk_class_in_its_lease_and_follows_the_switch` in crates/node/tests/ebs_disk_class_boot.rs. It also checks that the first lease the node enrols with carries the class. Red with the class left out of the lease the node writes, and with the enrolment lease not stamped.
- AC-5: NOT-RUN: part b (the ranking tiers) is not built yet.
- AC-6: NOT-RUN: part b is not built yet.
- AC-7: NOT-RUN: part b is not built yet.
- AC-8: NOT-RUN: part b is not built yet.
- AC-9: NOT-RUN: part c (let go) is not built yet.
- AC-10: NOT-RUN: part c is not built yet.
- AC-11: NOT-RUN: run with parts b and c.
