# A monitor's backup claimer reads before it writes

## Serves

The cost rule that requests scale with nodes and bytes, and the alerting spec's "1 conditional-create PUT to claim a slot". Measured on three nodes over RustFS (provisional): a monitor run made 2 claim PUTs, not 1. Two live nodes try each monitor (the primary and a backup); the backup swapped blind with its hint from the last run, lost, and fell back to a read, so every run paid one failed PUT (priced like any PUT) and one read for nothing.

## Change

A node that is a monitor's backup (second by rendezvous) waits `serverless.alerting.backup_grace_millis` (default 10 s) after the slot is due, then claims without its hint, which reads the claim register first. When the primary has claimed the slot, that read ends it: no write. When the primary is gone, the backup claims and runs the monitor a grace later than the primary would have. A grace of 0 is the old behaviour (both nodes swap at the due time; the backup uses its hint).

## Acceptance criteria

- AC-1: at the due time a backup makes no claim; exactly one node runs the slot.
- AC-2: after the grace the backup's tick loses the slot with no write.

## S3 request budget

Row `alerting.backup_claim.puts`: 0. A run falls from 2 PUT to 1, about half the claim writes of a deployment.

## Switch

`serverless.alerting.backup_grace_millis`, default 10,000; 0 restores the old behaviour. The failover cost is a slot started up to the grace later when the primary is down.
