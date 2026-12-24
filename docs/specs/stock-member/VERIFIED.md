# Verified: stock member

- AC-1: slice 1a: `cargo test -p oss-node --all-features --lib` 2,369 passed, 0 failed; the binary-start tests `a_retired_node_leaves_its_shard_to_the_next_writer_at_once` (crates/node/tests/server/boot_retire.rs, 8 tests) and crates/node/tests/leave_window.rs (2 tests) pass with the start going through the profile; no assertion edited. The no-stock step is CI's.
- AC-2: `stock_and_an_unknown_name_refuse_the_start_with_a_reason` (slice 1a's reason; the feature-naming reason lands with 1b). The settings' warnings are printed before the refusal.
- AC-3: `scripts/check-mode-branches.py` and its planted cases in `scripts/selftest-checks.py` (the profile reading the storage mode, a profile that no longer reads the coordination, and the profile allowed both its patterns).
- AC-4: `the_seam_is_a_bootstrap_one_named_by_the_setting`; `scripts/check-providers.py` holds the `docs/providers.md` row.
- AC-5: NOT-RUN: slice 1b.
- AC-6: NOT-RUN: slice 1d, needs the stock rig.
- AC-7: NOT-RUN: slice 1b.
- AC-8: NOT-RUN: slice 1b.
- AC-9: NOT-RUN: slice 1c.
- AC-10: NOT-RUN: slice 1c.
- AC-11: NOT-RUN: slice 1d.
- AC-12: NOT-RUN: slice 1b.
- AC-13: NOT-RUN: slice 1b.
- AC-14: NOT-RUN: slice 1b.
- AC-15: NOT-RUN: slice 1b.
