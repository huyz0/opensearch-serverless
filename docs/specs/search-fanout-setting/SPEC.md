# Search fan-out: the width is a setting

## Serves

A search over N shards asks them with `fanout::run` at a width fixed at 8 (`shards.min(8)`, crates/node/src/coordinate.rs). An index with 100 shards is read in 13 waves, and each wave is a few sequential blob round trips, so a wide cold index pays roughly `ceil(shards / 8)` times one shard's latency (estimated from the code, not measured). The width multiplies worker threads, in-flight blob reads and request buffers, so raising a default needs a measurement; making it a setting does not.

## Decision

Two independent reviews, briefed with the code and the options (leave, setting, shared pool, parallel msearch) and not a conclusion, agreed: make the width a setting now with the default unchanged at 8; do not build a node-wide pool (nested fan-outs deadlock unless every caller keeps working itself, which the current design already does; the benefit is unproven); change the default only after a measurement; parallel `_msearch` last, behind its own setting. Both also flagged that the request scope cost capture should carry a splitting scope.

- `serverless.search.fanout.shards`: node scope, dynamic, default 8, 1 to 64. Read at each search.
- `fanout::run` carries the caller's whole request scope (`capture_scope`/`enter_scope`), so a splitting scope reaches its helper threads. Searches only ever hold a single-request scope today, so this changes nothing observable now.
- No request, format or memory-reservation change: the same calls overlap differently.

## Acceptance criteria

- AC-1: at the default width, behaviour and every existing test are unchanged.
- AC-2: a search makes the same number of requests and reports the same totals at widths 1, 8 and 64.
- AC-3: width 1 asks the shards one after another and a wider width overlaps them (the round-trip depth is lower), with a delay on each call.
- AC-4: helper threads of a fan-out carry a splitting request scope.

## Measurement before any default changes

On the in-process emulator with injected latency (provisional numbers): indexes of 8, 32 and 128 shards, cold and warm, with 1 and 32 concurrent searches; at widths 8, 16 and 32 record p50 and p99, peak threads, peak `RequestBodies` in use, peak in-flight reads, with request counts equal. Raise the default only if wide cold p99 improves by a clear margin (at least a quarter) with no rise in refusals or in narrow searches' p99 under load.
