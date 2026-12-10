# Verified: EBS open items

- AC-1: MET: `crates/node/src/ebs_drain/tests/pause.rs` (`a_first_commit_kept_here_is_asked_of_others_before_the_release`, seen failing with an absent-generation look answered as gone; `a_paused_writers_set_at_the_registers_generation_is_asked_under_any_term`, seen failing with the union at the key removed); the look in `crates/node/src/ebs_drain/tests/wiring.rs` (`ac11_a_look_reads_the_descriptor_and_the_register_and_tells_the_cases_apart`, seen failing with the old answer).
- AC-6: MET: `docs/specs/ebs-drain/SPEC.md`, the "Not in 3b" paragraph.
- AC-2: NOT MET, NOT-RUN: the drain field in the lease is a later slice.
- AC-3: MET: `crates/node/src/boot/copy_confirm/ebs_drain.rs` (`a_stopped_node_stops_its_running_drain_and_starts_none_later`, on the condvar sleep; seen failing with the stop not reaching the evacuation, with an install after the stop allowed, and with a stopped evacuation allowed to spawn) and `crates/node/tests/ebs_drain_boot.rs` (no `ebs-drain` thread left after the node drops, counted on Linux; seen failing with the node's stop hook removed).
- AC-4: NOT MET, NOT-RUN: holder copy stats are a later slice.
- AC-5: NOT MET: the absent-register look adds no read (`crates/node/src/ebs_drain/tests/pause.rs`, one look when nothing is kept); the budget rows are checked when the last slice lands.
