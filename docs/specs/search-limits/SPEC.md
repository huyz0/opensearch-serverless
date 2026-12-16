# Search time limits: `timeout`, `cancel_after_time_interval` and a cancel flag

## Serves

Stock OpenSearch bounds a `_search` by time: `timeout` (body or URL) makes the shards stop and the response say `timed_out: true` with what was found, and `cancel_after_time_interval` (URL, or the cluster setting of the same name) cancels the search with `task_cancelled_exception`. Both were accepted and ignored here ([search-body-timeout](../search-body-timeout/SPEC.md), [search-url-params](../search-url-params/SPEC.md)), so a slow search ran to its end.

## Change

- Each `_search` carries a `Control` on its thread: a cancel flag, a `cancel_after` and a `timeout`, each read by the shards the search fans out to. It costs one small allocation and a few relaxed atomic reads a shard; no blob request, no timer thread.
- `timeout` (body, or the URL which replaces it) is read in milliseconds, rounded up; `-1`, `0` and a text that is no time value set none. When it is spent, the coordinator asks no shard it has not started (the first shard is always asked) and answers the merge of the shards that answered with `"timed_out":true`. The shards left out count as successful in `_shards`, as stock counts a shard that timed out.
- `cancel_after_time_interval` (URL) cancels the search once it has run that long: the shards not started are not asked and the search fails whole with 400 `task_cancelled_exception`, even when some shards had answered.
- Settings, persisted and dynamic: `serverless.search.default_timeout_millis` and `serverless.search.cancel_after_millis` (default 0, no limit) apply to a search that names none.
- A one-shard search is cancelled before its shard opens. Inside a shard the limits are read too: [search limits inside a shard](../search-limits-in-shard/SPEC.md).
- A request's value never lifts a node default: `-1`, `0` and text that is no time value mean the default applies (stock lets `-1` clear it). A `cancel_after_time_interval` that is no time value is ignored, where stock answers 400.
- `timeout` is read before each shard starts, and up to `serverless.search.fanout.shards` (default 16) shards start at once, so it leaves a shard out only when the index has more shards than that or the clock ran out before the fan-out began.
- The limits also apply to the `_search` that opens a scroll or reads a point in time. Not here: `_msearch` items, `_count`, scroll pages, a cancel by task id (`Control::cancel` has no caller outside tests until [search tasks](../../compatibility.md) land) and a cancel on a client disconnect.
- A search that finishes just past `cancel_after` is cancelled, its work spent, as stock cancels at its next check.

## Acceptance criteria

- AC-1: a body `timeout` sets the limit in milliseconds (`30s`, `1.5s`, `100ms`, ` 5 m `, `2h`, `1d`; under a millisecond rounds up to 1); `-1`, `0` and an absent key set none.
- AC-2: the URL `timeout` replaces the body's; `-1` or text that is no time value clears it.
- AC-3: over several shards, a spent `timeout` leaves out the shards after the first, answers `"timed_out":true` with what the first shard collected before its own check stopped it, and `_shards` counts every shard as successful.
- AC-4: a `timeout` not yet spent changes nothing: `"timed_out":false` and every shard's hits.
- AC-5: a search cancelled by flag or by `cancel_after` before its shards run, or after every shard answered, fails whole with `task_cancelled_exception`; so does a one-shard search.
- AC-8: the URL `cancel_after_time_interval` and the node defaults reach the search: a 1 ms interval cancels a search over two shards and over one, and `limits_of` lets the URL replace the cancel default and never lifts a default.
- AC-6: a limit reads from the start of the search; `0` is none; the control installed for a thread is that thread's until dropped, then the previous one is back.
- AC-7: the settings `serverless.search.default_timeout_millis` and `serverless.search.cancel_after_millis` are registered, dynamic, node-scope integers from 0.

## S3 request budget

None: the checks read memory only.

## Switch

None: a limit exists only when the request or a setting asks for one, and the default is none.

## Tests

`crates/reader/src/dsl/{source_tests,url_params}.rs`, `crates/node/src/search_stop_tests.rs` and `crates/node/tests/it/search_limits.rs`.
