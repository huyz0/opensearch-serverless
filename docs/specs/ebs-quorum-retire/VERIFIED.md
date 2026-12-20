# Verified: a node leaving closes its own epochs

Tests: `cargo test -p oss-writer --test it quorum_log::retire` (crates/writer/tests/it/quorum_log/retire.rs). Planted faults: the retire not ending the epoch failed `a_retired_log_leaves_its_epoch_closed_so_a_node_back_on_a_new_disk_writes`, `a_retire_while_an_append_may_be_in_flight_ends_nothing_but_opens_no_more` and `a_retiring_committer_closes_its_idle_epoch_and_takes_no_more_windows`; the retire not refusing opens failed those three and `a_retire_with_no_epoch_opened_writes_nothing`.

- AC-1: `a_retired_log_leaves_its_epoch_closed_so_a_node_back_on_a_new_disk_writes` (closed at 2, the zone-b peer down, the process on a new disk opens epoch 2 and lands an append), and `without_the_retire_the_epoch_stays_open_and_the_node_back_on_a_new_disk_is_refused` (the wedge itself).
- AC-2: `a_retired_log_leaves_its_epoch_closed_so_a_node_back_on_a_new_disk_writes` (Terminal "the node is retiring", and take_closed answers the epoch).
- AC-3: `a_retire_while_an_append_may_be_in_flight_ends_nothing_but_opens_no_more` and `a_retiring_committer_closes_its_idle_epoch_and_takes_no_more_windows`.
- AC-4: `a_retire_with_both_peers_down_leaves_the_epoch_to_the_next_process`.
- AC-5: `a_retire_with_no_epoch_opened_writes_nothing` and the second retire in `a_retire_while_an_append_may_be_in_flight_ends_nothing_but_opens_no_more` (the metered register counts unchanged).
- AC-6: NOT-RUN: no booted test; seen on kind instead (operator EBS run, 2026-12-20, log in the project files under operator-ebs-kind): the drained `ebs-ingest-b8d64da6-1` logged `quorum log retired` with `closed: true`, its register showed epoch 1 `closed 22`; the next scale-out started it on a new disk with its epoch-1 peer drained and gone, and it opened epoch 2 with no refused open and took 1,000 writes.
- AC-7: `a_retire_past_its_deadline_ends_the_epoch_and_leaves_the_close_to_a_later_try`.
