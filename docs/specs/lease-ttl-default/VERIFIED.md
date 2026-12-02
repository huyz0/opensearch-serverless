# Verified: lease-ttl-default

- AC-1: `a_file_store_node_takes_the_defaults` in crates/node/src/boot/config/tests.rs.
- AC-2: `a_lease_lifetime_set_is_used_as_set` in crates/node/src/boot/config/lease_timing.rs and `what_cannot_be_used_is_refused_by_name` (below 3 ms is refused) in crates/node/src/boot/config/tests.rs.

Not covered here: the live idle re-measure on three nodes over RustFS (reported in the thread).
