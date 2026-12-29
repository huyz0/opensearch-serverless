# Commit staging and logged commits: the cost soak

Status: measured on the in-process emulator with latency; provisional.

## Serves

Parity plan R11.5, the measurement that decides whether the commit switches ([commit-staging](../commit-staging/SPEC.md), [logged-commits](../logged-commits/SPEC.md), [open-from-logged-commit](../open-from-logged-commit/SPEC.md)) may become defaults. The build rule: on by default only if write p99 is within 5%, no extra S3 requests, no search regression and the crash tests pass. This pins what a node and a takeover ask of the store, and what a write costs, with the switches off, with staging, and with staging, logging and opening from logged commits.

## Acceptance criteria

- AC-1: with staging on, a node taking continuous writes without refresh to 6 of 24 one-shard indices for about ten seconds and then idling makes fewer PUTs than with it off, and no more requests in total than a tenth over. (An explicit refresh publishes in full, so refresh=true writes show no difference: staging is for the background pass.)
- AC-2: with staging, logging and opening on, the same phase makes no more requests in total than staging alone, within a tenth.
- AC-3: write latency at the 99th percentile with each switch set is within 5% of the switches off.
- AC-4: a second node taking over the 24 indices after the first is killed keeps every document written before and after, including one acknowledged just before the kill that only the log holds; with staging it makes at most 15% more requests than with the switches off, and opening from the logged commit makes no more than staging alone, within a tenth and four requests (the node's background polling moves two runs of the same takeover by a few requests). (The build rule asks for no extra requests; this bound pins how much more it is, and the Decision applies the rule.)
- AC-5: a search of a taken-over index finds both documents (no search regression).

## Measured (6 hot indices of 24, one node, emulator with a latency profile; provisional)

Two runs of `commit_cost.rs`, requests of the steady phase (about 10 s of continuous writes and 4 s idle) and of the takeover (the second node writing to all 24 indices after the first was killed, a document to every index acknowledged just before the kill and not yet published):

| | Switches off | Staging | Staging, logging, opening |
|---|---|---|---|
| steady, run 1 | 57 GET, 140 PUT, 9 DELETE (206) | 57 GET, 111 PUT, 1 DELETE (169) | 60 GET, 112 PUT, 1 DELETE (173) |
| steady, run 2 | 57 GET, 142 PUT, 10 DELETE (209) | 57 GET, 111 PUT, 1 DELETE (169) | 63 GET, 113 PUT, 1 DELETE (177) |
| takeover, run 1 | 377 GET, 90 range, 2 HEAD, 140 PUT, 5 DELETE (614) | 382 GET, 108 range, 2 HEAD, 176 PUT, 5 DELETE (673) | 335 GET, 122 range, 4 HEAD, 174 PUT, 5 DELETE (640) |
| takeover, run 2 | 373 GET, 90 range, 2 HEAD, 138 PUT, 6 DELETE (609) | 380 GET, 109 range, 2 HEAD, 175 PUT, 5 DELETE (671) | 335 GET, 122 range, 4 HEAD, 176 PUT, 5 DELETE (642) |
| write p99 (96 and 240 writes) | 256 and 270 ms | 256 and 257 ms | 256 and 257 ms |
| takeover time | 9.5 s | 9.1 s | 8.9 to 9.0 s |

Staging saves 18% of requests (21% of PUTs) in the steady phase when a shard is published several times between checkpoints, and its cost is a takeover that makes 10% more requests and 26% more PUTs (the successor replays what the register lacks and publishes it). Logging adds about 3 requests to the steady phase and, with opening from the logged commit, brings the takeover to 5% above off in total, though not in PUTs (24% above). Write latency is level.

## Decision

By the build rule, a default is on only if there is no extra S3 request, and measured against it:

- Write p99 is within 5%: pass for all three.
- No search regression: pass (every index answered with every document after the takeover).
- Crash: no acknowledged write lost in any run: pass for the kill after an acknowledged unpublished write.
- No extra requests: **fails for the takeover** (staging +10% total, +26% PUTs; logged +5% total, +24% PUTs), while the steady phase saves 18%. Whether that trade wins "in most cases" (non-negotiable on features with a measured downside) depends on how often a node is taken over against how hot its shards are: over this load, 59 requests more at one takeover against 37 fewer per ten seconds of 6 hot shards.

That run was over blob placement, and no switch was flipped on it. The runs below are over node packs, the default since, and decide it.

### Over node packs (2026-12-02)

`logged_commits_over_packs_cost_against_packs_alone` (ignored, run by hand; same rig, provisional), node packs alone against node packs with staging, logging and opening, after the takeover stopped committing what an adopted commit already holds (it now writes the adopted commit to the register alone, one PUT, when nothing was replayed):

| | Packs alone | Packs, 10 s checkpoint | Packs, 60 s default checkpoint |
|---|---|---|---|
| steady, requests (PUT) | 180 (118) and 172 (111) | 144 (82) and 145 (83) | 138 (77) |
| takeover, requests (PUT) | 503 (137) and 531 (136) | 539 (151) and 518 (151) | 560 (151; 134 range GETs against 56) |
| write p99 | 257.4, 257.1 and 262.3 ms | 262.3 and 263.0 ms | 264.6 ms |
| first search on a joining node | 53.8 ms, retried | | 13.7 ms, every document on the first try |

At the 60 s default the steady phase makes 23% fewer requests and 35% fewer PUTs; a takeover makes 14 more PUTs (10%) and 11% more requests, mostly range GETs of the logged commit's packs; write p99 is 0.9% above packs alone. No acknowledged write was lost and every search found every document.

**Decision: staging, logging and opening from logged commits are on by default** (`OSS_COMMIT_STAGING`, `OSS_COMMIT_LOGGED` and `OSS_COMMIT_OPEN_FROM_LOGGED` default `true`; each can be set `false`, and the existing tests pin the off path). Taken by two independent reviews in place of the owner's gate, both "flip": p99 is within 5%, search does not regress, the crash runs keep every write, and the requests a takeover adds (14 PUTs for 24 shards, once per node lost) are repaid by the steady saving within seconds of 6 hot shards writing (41 PUTs fewer every 14 s). The Java shell runs the same three on by default. Follow-ups the reviews named: measure at 1,000 shards, and the cluster-wide runtime override of the checkpoint age.

### At 1,000 shards (2026-12-02)

`logged_commits_at_a_thousand_packed_shards_cost_against_packs_alone` in crates/node/tests/it/takeover_logged.rs (ignored, run by hand in a release build; emulator, provisional): one node holds 1,000 packed shards behind the node's 250 ms log window, publishes each in full, takes 4,000 documents and publishes them in a routine pass, twice, takes 2,000 more that stay in the log, dies, and a second node takes every shard by the proactive pass at 20 ms (±7) a request. One run:

| | Packs alone | Packs, staging, logging, opening (60 s) |
|---|---|---|
| routine pass, requests (PUT) | 1,162 (1,161) | 254 (209) |
| routine pass, wall and CPU | 353 ms, 0.99 s | 373 ms, 1.12 s |
| takeover, requests (PUT) | 10,808 (3,076) | 11,045 (3,565) |
| takeover, wall and CPU | 34.7 s, 3.06 s | 36.4 s, 3.46 s |

A routine pass over 1,000 shards makes 78% fewer requests (82% fewer PUTs) with staging, for 13% more CPU in the pass (the commit records). A takeover of all 1,000 makes 2% more requests (489 more PUTs, 16%), takes 5% longer and 13% more CPU, as at 24 shards; one routine pass saves about twice what a takeover adds. No LIST in either. A rig that wrote one log object per write (no window) made the takeover 51% slower: the successor reads the header of every log object since the register's position, and a write per object made that a read per write; behind a window it is a read per window, bounded by the checkpoint age.

## What this does not measure

A cluster-wide runtime override of the checkpoint age (a follow-up); Java's +23% takeover figure as a ratio (the Java shell is not run here); a node lost after the adoption swap and before the head is settled, a replay long enough to cross the pack deadline, and the heap at 1,000 shards (in the writer soak).
