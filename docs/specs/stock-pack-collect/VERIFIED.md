# Verified: collecting node packs on Rust stock members

- AC-1: `by_shard_registers_a_commit_names_its_pack_with_no_descriptor_until_it_is_removed` (`cargo test -p oss-writer --test it pack_commit_refs`: 13 passed) and the named case of `a_stock_member_reads_the_registers_and_the_snapshots_in_progress` (`cargo test -p oss-node --all-features --test pack_collect_pass`: 8 passed), seen red with the pass not set to read the registers alone (the named pack was deleted).
- AC-2: `a_stock_member_whose_gate_is_shut_runs_nothing` (no request, nothing run), seen red with the gate ignored.
- AC-3: the held and the unheld cases of `a_stock_member_reads_the_registers_and_the_snapshots_in_progress`, seen red with the stock holds ignored; `a_snapshot_in_progress_holds_its_indices_and_no_other` (`cargo test -p oss-node --all-features --lib -- stock::data_plane::packs`).
- AC-4: NOT-RUN: the rig run `docs/specs/stock-pack-collect/rig_collect.py` is in progress.
