# Live branches over object storage

## Acceptance criteria

- AC-1: Independent hosts open a provisioned source using its prefix alone. No local durable authority or notification is required.
- AC-2: A cluster fork captures the latest published revision without enumerating logical indices or waiting for in-flight uploads. A scoped fork validates one standalone descriptor at its captured revision.
- AC-3: Child changes survive restart and stay isolated from source changes. Concurrent conditional changes have one winner.
- AC-4: A cached uncontended publication uses one conditional object creation including its index path. Measure cold, contended and collection costs separately.
- AC-5: A collector fences racing pins, preserves visible revisions and retries incomplete work. Dropping a stopped child releases its pin.
- AC-6: Exercise 10 million logical indices and bound cluster fork requests independently of index count.
- AC-7: A new source can persist a fixed writer roster. Independent owners publishing to separate journals each use one PUT per warm publication. Restart and takeover keep each key on its original journal.
- AC-8: A fork validates a consistent vector of journal revisions or returns a retryable conflict. Ordered listings merge all journals and collection respects every pinned revision. Fork work depends on roster size.
- AC-9: New serverless sources require no writer IDs. An ingest member joining or leaving redistributes stable journal partitions through live membership without rewriting published keys or scanning the index population.
- AC-10: Existing and replacement owners use the same durable locations for shard heads, files and manifests. Verify warm request counts on both sides of a membership change and fence a stale conditional update. Exercise forks across the change and ten million descriptors.
- AC-11: A new opt-in wide layout routes thousands of independent journals without changing established prefixes. Batch tip discovery, validate the entire cut, bound skew recovery, and test takeover, collection and restart. Measure request counts for balanced and skewed journals separately.
- AC-12: A wide source can coordinate a fork through live peers while journals advance during discovery. A missing witness, restarted peer or rival publication must never authorize a mixed cut. A failed coordinator cannot leave publishers stopped. Test the signed transport, GC fencing and normal request counts. Wide membership accepts up to the transport view bound.
- AC-13: A stalled peer round cannot stop publication. Use passive per-journal evidence and skip validation of fully witnessed groups. Reject ambiguous orderings. Meter publication, discovery and fork traffic separately, including ten million descriptors and a simulated fleet with thousands of publishers.
- AC-14: An opt-in logical layout embeds a nondecreasing timestamp in each journal publication. Both scopes complete under continuous single-journal publication using a finite upper vector and a protected GC interval. Multi-journal publication requires proof of a common boundary or a retryable conflict. Preserve warm request counts and legacy semantics. Test restart, abandoned reservations, GC overlap, late uploads and ten million descriptors. Document timestamp and liveness assumptions.
- AC-15: On a logical source an explicit global fork uses one authenticated peer decision per cut and no writer clock comparisons. Include completed predecessors, exclude post-decision attempts and reject ambiguous journal boundaries. Exercise both scopes, missed peers, late uploads, stale rounds, GC, uninterrupted publication and request counts at ten million descriptors. State the distinction between causal publication order and physical S3 completion order.
- AC-16: Recover durable creation requests for both scopes without moving committed pins. Bound CAS retries and report lifecycle status.
- AC-17: Deny new grants on retirement, retain shared revisions through a bounded safety window and fail closed when clocks or outstanding work are uncertain. Resume cleanup after restart.
- AC-18: Withdrawn by ADR 0216 (detached branch security). Was: Require current source eligibility and explicit child permissions. Coordinate gateway cancellation before confirming revocation.
- AC-19: Compare source search and write p99, normal request counts, cold opens and cleanup during churn. Require the repository gate and real multi-host evidence before production enablement.

- AC-20: Withdrawn by ADR 0216 (detached branch security). Was: An opt-in secured logical deployment binds a stored user to a concrete source index and an independent branch grant. Refuse unsupported scopes. Separate read and write grants. No source document publication consults the access register.
- AC-21: Withdrawn by ADR 0216 (detached branch security). Was: Admission and a policy fence compete on one conditional register. A policy fence cancels active HTTP streams across hosts and cannot report success until every prior operation releases its ticket. A timeout or lost acknowledgement cannot count as a release.

- AC-22: Withdrawn by ADR 0216 (detached branch security). Was: Overlapping requests share a gateway registration but each must check its own grant. Admit more than 64 KiB of grants, bound memory per operation and retry transient acknowledgement failures without inferring process death.
- AC-23: Withdrawn by ADR 0216 (detached branch security). Was: Extend source checks to API token identities with separate grants. Hold the gateway registration through TCP TLS output, including multiplexed HTTP/2. Interrupt the connection on revocation before acknowledging the drain. Reject uncoordinated protocols.
- AC-24: Withdrawn by ADR 0216 (detached branch security). Was: Exercise interruption and recovery with independent gateway instances and an object-store outage. Count storage operations and state which host and network conditions were simulated.

- AC-25: On warm source deletion and recreation, retain UUID isolation, release the new head and distinguish superseded old heads from busy ones without another store request.
- AC-26: Withdrawn by ADR 0216 (detached branch security). Was: Limit token expiry to the originating TLS connection. Keep policy revocation coordinated. Eliminate admission polling for TLS connections without authorized output.
- AC-27: Withdrawn by ADR 0216 (detached branch security). Was: Reduce registration bytes and overlapping authorization traffic. Use bounded retries and preserve the source publication request budget.
- AC-28: Withdrawn by ADR 0216 (detached branch security). Was: Exercise process loss and interrupted storage. Permit recovery only after positive fencing evidence and reject stale recovery attempts.

- AC-29: Withdrawn by ADR 0216 (detached branch security). Was: Grow registration capacity on demand across bounded pages. Close admission before checking pages and revalidate late joins. Preserve the inline request budget.
- AC-30: Withdrawn by ADR 0216 (detached branch security). Was: Automatically retire a supervised gateway or exclusive writer after confirmed child exit. Preserve other live registrations, fence delayed writes and fail closed without positive termination evidence. Keep ordinary source writes free of added object requests.

- AC-31: Withdrawn by ADR 0216 (detached branch security). Was: Bind supervised children to a durable per-host boot incarnation before launch. A new Linux boot retires only the previous boot's registrations, policy fences and mounts. Preserve concurrent processes on the same boot, including after a supervisor restart.
- AC-32: Withdrawn by ADR 0216 (detached branch security). Was: Require an immutable, deployment-specific external termination receipt before remote recovery. Deny missing or invalid evidence, retry interrupted cleanup and tombstone terminated host identities. Keep host coordination off normal reads and writes.

- AC-33: Withdrawn by ADR 0216 (detached branch security). Was: A peer can finish a stranded external branch grant or revocation using S3 alone. A late original write cannot overwrite a newer grant. Preserve live transport acknowledgements and exclusive source fences. No new requests on successful ordinary source publications or inline permission changes.

- AC-34: Withdrawn by ADR 0216 (detached branch security). Was: An S3 peer can fence a stalled supervised source policy writer, settle its last recorded conditional publication and reopen only after gateway acknowledgements. Reject stale recovery and late intents. Do not let resumed handlers borrow newer authority or remove possibly published content. No extra ordinary publication requests.

- AC-35: Meter publication, source reads, branch admission, output and GC together. A warm logical writer drains its own small backlog without discovery LISTs or rereading cached predecessor links. Manual recovery still discovers remote work. Reclaim superseded payloads and preserve every occupied slot.
- AC-36: Mount an existing logical branch without sweeping the source journals. Use authenticated peer observations to bootstrap global capture, retaining durable validation and fail-closed behavior on incomplete evidence.
- AC-37: Withdrawn by ADR 0216 (detached branch security). Was: Coalesce overlapping admission and output checks without accepting any read started before its caller. Optionally relay gateway cancellation checks through an authenticated source peer. Reject stale or mismatched replies and retain direct authoritative checks on peer failure. No polling on an unused gateway.

- AC-38: Eliminate duplicate S3 requests on warm pack reads after refresh. Preserve remote publication and delete visibility, read bounds, pinned views and the uncontended publication budget. Compare against the direct source in the loopback probe.
- AC-39: Allow an explicit storage-for-requests trade-off for small superseded manifest, shard head and pack ledger records. Preserve every occupied slot, reclaim large payloads and keep default reclamation unchanged. Verify stale writer exclusion, restart, scoped pins and GC request counts.

- AC-40: Let an operator turn off retained metadata on a live logical deployment. Atomically rewind collection once, keep pinned revisions readable and resume safely after failure or restart. Preserve occupied receipt slots and the normal publication request budget.
- AC-41: Amortize background collection control PUTs over up to 2,048 publications. Skip the preliminary fence when there is no destructive work. Preserve manual page bounds, fairness, stale writer rejection and the losing collector's retry behavior.

- AC-42: An opt-in versioned journal publishes with one conditional PUT on a warm uncontended path. Reject a stale writer after reclamation and recover ambiguous acknowledgements without replaying a successful operation.
- AC-43: Reclaim superseded versions with exact version deletes and zero journal GC PUTs. Preserve current trees and both kinds of pins across concurrent capture, retirement and restart. Reject unsupported storage. Keep discovery bounded by journal count.

- AC-44: Under opposing writer clocks, a plain logical or versioned capture must never include a manifest while omitting its previously published pack. Require a witnessed or stable cut across journals. Fail closed on ambiguous concurrent movement, including recovery retries.

- AC-45: A branch's security equals its source's at the cut, including sharded user and tenant sets, for both a cluster and a single-index fork. A later source change is not visible on the branch, and a branch change is not visible on the source.
- AC-46: A source created before security was journaled publishes its existing security sets into the journal once, idempotently, before its first fork; a fork before that is refused, and a key that is neither a register nor a DocSet blob is refused. A copied register is fenced in the backing store so a writer still on it fails instead of losing its change; the copy is refused while a branch holds a pin, and a branch forked before it is refused at mount.
- AC-47: A source whose access register still holds a gateway registration or an unfinished policy fence refuses to open; a grant alone does not. A managed child boots with any edge listener, refuses to serve without security outside a local test, and admits requests with no store request beyond an ordinary cluster's.
- AC-48: An API token or on-behalf-of token admits only on the deployment that issued it: source tokens admit no one on a branch and branch tokens no one on the source; tokens of a source or plain cluster are unchanged.
