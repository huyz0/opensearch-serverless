# Security snapshots after local policy changes

## Change

A security snapshot known to predate a local management write cannot authorize
another request, including when its reload fails. Every attempted policy write
invalidates the snapshot after the attempt, whether it succeeds or returns an
error: a response can be lost after the register changed. Bulk PATCH invalidates
once when the attempted batch ends, including a partial failure, so the
completed request cannot retain a revoked grant or trigger one reload per
document. Validation failures before writing do not invalidate.

This tightens ADR 0043's fail-closed rule. No storage format, propagation protocol,
setting or background task changes. Existing remote-change propagation remains
lazy: normally one refresh interval, at most three intervals after the last
successful snapshot during a store outage. Requests overlapping a policy update
can finish under its earlier snapshot.

## Acceptance criteria

- AC-1: After DELETE, PUT, single PATCH or bulk PATCH revokes cached credentials locally, a failed reload returns 503, never a cached successful login. Recovery rejects the old credentials and accepts a replacement password where applicable.
- AC-2: A bulk PATCH that commits one revocation and fails its next write invalidates the local snapshot; its next request observes the partial result or returns 503. A lost register-write response also invalidates even though the management request failed.
- AC-3: Two HTTP nodes sharing only an isolated emulator preserve the remote staleness bound during an outage. The updating node refuses immediately; the other refuses at exactly three refresh intervals. A restarted node cannot authenticate without loading policy and, after recovery, reads the revocation.
- AC-4: Exact metered request and byte assertions cover cold/warm snapshots, local updates, failed refresh/backoff, idle time, recovery. No LIST, new polling, fan-out write or unbounded retry is added; recovery reuses unchanged cached documents.
- AC-5: Existing recorded stock 3.10.0 Security API and authorization fixtures replay unchanged. The cost and outage differences are documented without claiming stock cluster-cache parity.

## S3 request budget

Requests scale with nodes and bounded operator-policy bytes (at most 1,000
documents per kind), never data indices or tenants. Successful writes and
steady-state requests keep their existing budget.
Invalidation is an atomic counter increment, but previously non-invalidating
failed writes now trigger a bounded lazy reload (five markers plus required
policy content, or one failed marker followed by backoff), deliberately paying that
cost rather than admitting with uncertain policy. An ordinary reload reads five
markers and required policy content. A kind above its 1 MiB cache budget can
reread unchanged content; concurrent missing content can restart a kind once.
These existing bounds are unchanged. Idle
nodes make zero requests. A failed first marker read is one GET, no bytes, followed
by at least one second with zero retry requests. A node with an invalidated
snapshot returns 503 throughout that backoff. Policy writes retain the existing
document-set request budget; invalidation never writes a notification to S3.

## Risks

Availability is deliberately reduced after an attempted local mutation with an
uncertain result: even an administrator receives 503 until policy reload succeeds.
An existing document-set bug can delete newly referenced content after a lost
PUT marker response; this change fails closed on that unreadable policy and
does not claim automatic recovery for that case. Other nodes do not receive this
local signal, and old binaries retain the old fallback until upgraded. This is not an immediate cluster-wide revocation claim.
