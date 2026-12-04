# Retain finite refresh claims across one reader request

A freshness check already obtains a finite writer claim, but the next commit reopen starts with no knowledge of it. If a later writer check fails, the same request can answer an older commit. Writer-less valid manifests also need the learned floor, including a consumed pushed commit followed by an older register.

## Acceptance criteria

- AC-1: carry a monotonic finite claim floor through one reader-shard request and all existing reopens/owner redirects. Later failed or lower checks, cached grants, owner release and visibility changes cannot erase it. A commit covering the floor can answer. With no learned floor the existing unreachable fallback remains.
- AC-2: real POST count/search refuse stale commits after later failed checks and after a writer-named pushed commit is consumed and a writer-less register is reopened. Writer-less covering commits succeed with all documents. Cover cold and warm readers.
- AC-3: keep the existing per-attempt calls, owner redirects and at-most-three reopens. Refusal may consume this full bound instead of returning a stale result earlier. No supplemental CHECK fallback, new heap allocation, persistent state, codec, timeout, setting or timer. Assert measured per-operation counts and bytes for all cold/warm REST cases and zero writes/list/head/delete/copy.

ADRs [0004](../../adr/0004-bounded-memory-and-streaming.md), [0018](../../adr/0018-tail-overlay-in-the-reader.md) and [0035](../../adr/0035-the-tail-overlay-is-on-by-default.md) govern bounds and existing freshness semantics. The floor is one stack integer per reader-shard request, not a cross-request/coordinator consistency promise. A separate transport fallback may later obtain a CHECK claim after failed record transfer; this fix does not add that behavior.
