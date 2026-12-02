# Verified: alerting-backup-claim

- AC-1: `a_backup_claimer_waits_then_reads_and_writes_nothing` in crates/node/tests/server/alerting_run.rs, three nodes over the emulator: the primary runs the slot, the backup asks nothing at the due time and loses after the grace with 0 PUTs. Seen red first: the first run of the test failed because the grace was computed from the slot's start, not its end.
- AC-2: `a_backup_claimer_waits_then_reads_and_writes_nothing` in crates/node/tests/server/alerting_run.rs, after the grace.
- The three older tests of the file pass unchanged (the grace is 0 unless set).
- Live, three nodes over RustFS: 2 PUT a run measured before the change; the live re-measure follows in the thread.
