# Model check of metadata management

## Serves

[ADR 0908](../../adr/0908-ebs-metadata-and-membership-without-the-object-store.md) (metadata and leases on the state group, G2a to G2c) and the index lifecycle it moves. Asked by the owner on 2026-12-19: "use TLA+ to model metadata management to see we miss any case for both S3 and local nodes only modes".

## Change

Two TLA+ models, their TLC configurations and a runner, in [docs/model/metadata](../../model/metadata/README.md). No product code changes. Findings go to the threads that own the code.

- `Formation.tla`: the backend records in the bucket's cluster config register (catalog, leases, and shards as G2c builds them) and the boot check of `boot/formation.rs`, with nodes of four binaries (main, G2a, G2b, G2c), concurrent first boots, lost CAS answers, settings updates, restarts with other settings or binaries.
- `IndexLifecycle.tla`: one index name through create, delete and create again, with the delete, its reclaim intent, the reclaim, the orphan sweep, points in time, writers whose cache misses the delete, and (local-nodes mode) each holder's GC; in S3 mode with every register and blob in the bucket, in local-nodes mode with descriptors, heads and commit registers on the group and segments on node disks.

Not modelled: the Raft group itself (ADR 0902's simulation), the quorum write log (docs/model/quorum-log), leases and takeover timing, copies and repair, pack GC, aliases and templates, change stripes as such (a writer's cache is stale for any time), backup and restore (ADR 0910 states a restore is a whole-cluster rollback).

## Acceptance criteria

- AC-1: TLC checks `Formation` with every node on one binary, G2b (`formation-g2b-only`) and G2c as built (`formation-g2c-only`), exhaustively with no violation of `TypeOK`, `OneHome`, `NoStranded` and `RecordStable`.
- AC-2: TLC reports `OneHome` violated when G2a and G2b binaries run in one cluster (`formation-g2b`, `formation-g2b-forward`) and when G2b and G2c binaries do (`formation-g2c`, `formation-g2c-forward`), and `NoStranded` violated for G2c's bucket check as the ADR amendment words it (a commit register) even with no two binaries at once (`formation-stw-g2c-adr`), while the check as built (a head) passes (`formation-stw-g2c-built`); each trace is stated in VERIFIED.md.
- AC-3: with the proposed rules (an absent key reads as `blob` once any record exists; a family recorded on the group changes a value older binaries compare) and G2c's check as built, TLC checks `formation-fixed` (binaries 2 to 4 at once) exhaustively with no violation.
- AC-4: TLC checks `IndexLifecycle` with one writer exhaustively in local-nodes mode (`life1-ebs`) and in S3 mode without points in time (`life1-s3-nopit`) with no violation of `LiveNamed` and `PitNamed`, and states how far the two-writer runs (`life-s3`, `life-ebs`) and the one-writer S3 run with a point in time (`life1-s3`) got.
- AC-5: each planted fault makes TLC report a violation: `reclaim_skips_check` (`bug-reclaim`, `LiveNamed`) and `purge_ignores_pins` (`bug-pins`, `PitNamed`).
- AC-6: the leak checks: with the orphan sweep on, `RegistersCleaned` and `DataCleaned` hold in S3 mode; in local-nodes mode `DataCleaned` holds and `RegistersCleaned` is violated, also with the reclaim always after its delete (`-late`); `HeadsCleaned` is violated in both modes; with the sweep off (the default) `RegistersCleaned` and `DataCleaned` are violated in S3 mode and `DataCleaned` still holds in local-nodes mode (`-nosweep`); each trace is stated in VERIFIED.md.
- AC-7: with the proposed sweep (`register_sweep`, `head_sweep`), `RegistersCleaned` and `HeadsCleaned` hold in both modes and both reclaim timings (`-fixed`), and `life1-ebs-fixed` has no violation of `LiveNamed`.

## Test plan

AC-2, AC-5 and AC-6 are the "seen it fail" checks: a property that never fails is not known to check anything. AC-5 removes one rule each (the reclaim's live check, the purge's pin read) and must be caught.

## S3 request budget

Unchanged: no product code. The fixes proposed cost: the formation rules none (the boot already reads the register; G2c's check lists one key under `shards/` as well, once in a cluster's life); the sweep over the group one range read per slice of the commit-register and head ranges, no S3 request.

## Switch

None: models and a script, not behaviour.

## Risks

- The model is not the code: a rule the code breaks and the model keeps is missed. Each action names the function it follows.
- Small bounds: two incarnations, one shard, one or two writers, terms and takes bounded. Cases that need more are missed.
- A LIST is one atomic snapshot and a register operation one step; a reclaim may take an intent at any time unless `ReclaimLate` holds, which over-approximates the 120 s delay on purpose (a descriptor removal answered with an error can land later on the group).
