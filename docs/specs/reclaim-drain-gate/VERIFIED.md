# Verified: reclaim-drain-gate

- AC-1: `one_node_of_the_fleet_drains_per_tick` in crates/node/tests/roles/reclaim_gate.rs: 1 of 50. Seen red first: the gate method it calls did not exist, so the test did not compile.
- AC-2: `a_node_that_has_seen_no_members_does_not_drain` in the same file.
- AC-3: `the_role_moves_when_the_drainer_leaves` in the same file.
- Live, three release nodes on RustFS (provisional), 5 idle minutes: reclaim LISTs went from 3 a minute (one a node) to 1 a minute (one node).

Not covered: a drainer dying with intents queued on a booted fleet.
