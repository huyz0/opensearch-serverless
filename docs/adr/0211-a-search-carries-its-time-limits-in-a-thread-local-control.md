# 0211: A search carries its time limits in a thread-local control

**Status:** Accepted after two independent reviews (2026-12-14), briefed with the diff and not the conclusion; both said accept with fixes, and the fixes are in the pull request.

## Context

Stock OpenSearch bounds a `_search` with `timeout` (partial results, `timed_out`) and `cancel_after_time_interval` (cancel). Here both were accepted and ignored. A search is not a task, and the by-query task registry holds 32 entries of 64 KiB each, which cannot hold a node's search rate.

## Decision

- Each `_search` creates one `Control` (a cancel flag and two millisecond limits, read with relaxed atomics) and installs it on its thread; the coordinator reads it once on that thread and lends it to the shard fan-out. No registry, no timer, no blob request.
- `timeout` stops asking shards not yet started and answers `timed_out: true`; `cancel_after_time_interval` and the cancel flag fail the search whole.
- Defaults are the persisted dynamic settings `serverless.search.default_timeout_millis` and `serverless.search.cancel_after_millis`, both 0 (none).

## Refused

- A task entry per search in the by-query registry: bounded at 32, and charged 64 KiB each.
- A timer thread that flips flags: a thread and wake-ups for a limit most searches never set.
- Checking inside a shard now: a later slice, with its own cost to measure.

## Consequences

- A limit is met at a shard boundary; most indexes start every shard at once, so `timeout` rarely leaves one out until the in-shard check lands.
- The same control is the hook for cancelling a listed search by id.
