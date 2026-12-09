# A write to a shard whose owner just died waits for the new owner

## Serves

The goal that a node loss costs a write latency, not an error. Today a write forwarded to an owner that is gone fails at once with 503 (`unavailable_shards_exception` or `owner_gone_exception`, `crates/node/src/cluster_owner.rs`); only 429 carries `Retry-After`. Stock OpenSearch's coordinating node holds the request and retries against the new primary for up to a minute. Detection of a dead host takes up to about 80 s today ([lease TTL](../lease-ttl-default/SPEC.md)) and about 10 to 20 s after a process crash ([ADR 0016](../../adr/0016-native-transport-and-early-revoke.md)), so a client sees errors for that whole window unless it retries.

## Change

- A write group whose forward fails for a reason that means "no owner right now" (`Refused`, `Gone`, `NoPeer`, a not-owner answer with no holder named, a connect or call timeout) is held on the node that received it and placed again, with a bounded back-off, until it lands, the hold window ends, or the memory budget for held groups is full.
- Cluster setting `serverless.write.hold_millis`: how long a group waits, default `0` (today's behaviour) until measured; `0` disables. Dynamic, persisted, no env.
- Held bytes are reserved from the transport pool before the wait and released on landing or expiry; past the cap a group fails at once with 503 and `Retry-After`, as now.
- Every failed write that is retryable carries `Retry-After`.
- No S3 request is added by the wait beyond the existing re-placement (one lease read and, when the head names no one, one take). Re-placement is paced so a held group retries at most once per 500 ms and at most 8 times.
- Duplicates: a group that timed out after reaching the old owner may have been applied and logged. Replay on the new owner applies the log, so a re-sent group must be idempotent by item id and sequence; a group the old owner acknowledged is never re-sent (an ack means logged). A group with no ack that is re-sent is the same as a client retry and carries the same version-conflict rules.

## Acceptance criteria

- AC-1: with the setting 0, a forward to a gone owner fails at once with 503, as today (the existing tests pin it).
- AC-2: with a window of W ms, a group forwarded to a node that is killed lands on the next owner once its lease is revoked, and the client sees 200, in a test with a fault injector.
- AC-3: a group whose window ends fails with 503 and `Retry-After`; the wait is within W plus one back-off step.
- AC-4: a held group's bytes are reserved, never exceed the pool cap, and are returned on every exit (landed, expired, cancelled by a closing connection).
- AC-5: an acked write is never lost and never applied twice across a takeover, tested by killing the owner after the log append and before the ack.
- AC-6: the wait makes no S3 request of its own: counted in a request-budget row, with the retries bounded as above.
- AC-7: the setting is dynamic: a poll that changes it applies to the next group.

## S3 request budget

One lease read per re-placement attempt, at most 8 per held group, and only while the owner is gone. Idle and healthy paths add 0.

## Switch

`serverless.write.hold_millis`, default 0 until a fault run shows client-visible errors during a takeover fall to 0 with no extra requests and no duplicate writes; then the default moves to 30,000 in its own change after two independent reviews.

## Open

- Whether the hold belongs in the forwarder (`writer/redirect.rs` `forward`) or at the edge, so a bulk with many shard groups waits once. Prefer the forwarder: groups are the unit that fails.
- The first measurement: write-error window and recovery time after a killed node on RustFS, one process crash and one frozen process, before and after.
