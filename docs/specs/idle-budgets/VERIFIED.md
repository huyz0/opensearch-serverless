# Verified: idle-budgets

In-process emulator; the passes are called, with the clock the test gives them, 14,400 publish and hibernate passes and 60 janitor passes for the hour. Counts are exact; nothing about time is claimed.

- AC-1: `an_hour_of_passes_over_idle_held_shards_asks_for_nothing` in crates/node/tests/it/idle_hour.rs: 0 requests (gate: at most 16 a shard-hour; Java: 64 an hour for four shards). Seen red first: the row was blocked.
- AC-2: `an_hour_of_passes_over_hibernated_shards_asks_for_nothing` in crates/node/tests/it/idle_hour.rs: 0 requests. Seen red first: the row was absent.
- AC-4: `a_refresh_with_nothing_new_since_the_last_publish_asks_for_nothing` in crates/node/tests/it/idle_hour.rs: 0 requests for three refreshes of four published shards (32 before the change, seen red), and a PUT for a refresh after a write. At the shard: `a_refresh_with_nothing_new_writes_no_commit_point_and_its_publish_uploads_no_blob` in crates/writer/tests/it/publish.rs, and `a_refresh_with_nothing_new_commits_only_when_a_refused_merge_now_runs` in crates/shard-engine/tests/it/segment_merge.rs (the commit generation the role compares). The role's publish of that merge-only commit (the commit flag in WriterRole::refresh) is checked by reading only: no node rig here reaches a merge refused at one refresh and allowed at the next.
- AC-3: `an_hour_of_passes_over_idle_held_shards_asks_for_nothing` and `an_hour_of_passes_over_hibernated_shards_asks_for_nothing` in crates/node/tests/it/idle_hour.rs assert the four shards are still held or asleep after the hour.

Not covered: the node's own lease renewal (rows `lease.idle.*`), the orphan sweep and reclaim drain (off or empty), the timers' own threads, and a real clock. The Java's `held_idle.index_requests_per_hour` and `held_idle.node_requests_per_hour` rows stay blocked: they pin the Java's numbers, not a target.
