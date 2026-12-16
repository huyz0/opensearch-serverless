# 0213. Live branches from a persistent object index

Status: Proposed. Its branch authorization, gateway and supervision sections are superseded by [ADR 0216](0216-detached-branch-security.md).

## Context

A manifest CAS followed by a separate tracking write can lose a publication
on crash. A node-local catalog also loses the authority to resolve a cut on
host replacement. The source must remain writable while a fork is captured.

## Decision

Opt in when provisioning an empty source. Use the shared blob store as the
only authority. Keep runtime data such as node logs in their original
namespace. Store published namespaces in a persistent binary Patricia trie.
A conditional create at the next revision contains both the streamed logical
value and the new path from root to leaf in one journal. Sibling references address older
revisions below a split bit. Descending revision keys let a one-key LIST
locate the latest complete root. There is no second publication step. The
order within each journal covers metadata, merges, deletes and data uploads.
A cut represents published state and excludes uncommitted WAL overlays.

The first 32 bytes contain a predecessor revision, a random operation ID
and a truncated SHA-256 checksum binding them to the slot. The remaining
header contains generation, logical length, key and path lengths, the key
and an ordered sequence of split bits and sibling revisions. Numbers use
big endian encoding. A tombstone has generation u64::MAX. A lost response
can be resolved by operation ID even after GC. Keep slots occupied forever
to fence delayed conditional creates. External deletion or lifecycle expiry
can break this guarantee. Never share prefixes with legacy writers.

New CLI deployments store the layout identifier `partitions-v1:64` in
the control register. There is no list of writer names. Each journal has
a stable ordinal, cache and publication lock. The low six bits of the
UTF-16 Murmur3 index hash plus the shard number multiplied by 0x9e3779b9
with wrapping arithmetic identify the journal. Descriptors use shard zero.
Node pack streams map the producer ID to a partition using shard zero.
Existing scalar and writers-v1 prefixes keep their original layout.

Use rendezvous placement on partition numbers against the existing live
ingest lease view. Prefer each writer for the partition holding its own
packs. A tie uses Java node ID order. This choice keeps a writer's packs
with its assigned shard publications unless two producers hash to the
same partition. The bulk router, hand-back, capacity steering and reader
subscriptions all use this placement key. Ordinary lease renewals and
peer forwarding continue as before. When ingestion scales out, the
existing hand-back loop transfers active shards after the join settles.
An explicit cluster setting takes precedence over the new layout's
hand-back default. Shard head CAS still fences ownership. Stale views
can cause conditional retries but cannot redirect the durable path.
Ownership changes require no scan of cold indices or catalog rewrite.

64 partitions bound the concurrency of independent shard publication
and the size of each cut. Adding writers beyond that cannot increase
partition parallelism. Larger layouts would increase fork and cold-open
cost. No physical autoscaler is included.

Management reads the control register before sampling one tip per journal.
It probes the next slot of every journal except the last after sampling
that last tip. If those slots are absent, all captured roots coexisted at
the final LIST. On a collision, sample the moving journal last next time.
After eight failed attempts return a conflict without publishing a cut.
A fork conditionally adds the vector as one pin. GC checks pins over the
half-open interval from the old version to its successor and advances the
control generation before reclaiming. An earlier fork must have won the
CAS or retry. A later fork can only sample a root beyond the retirement.
With only unrelated scoped pins, keep the structural path and discard the
payload. Otherwise an obsolete slot shrinks to its 32-byte prefix. Cursor
publication follows successful work so a crash repeats an idempotent pass.
Stopping a child is a prerequisite to dropping its pin.

## Consequences

The branch registry including retired names is bounded to 64 KiB. A
cluster fork costs 129 requests on the first attempt after open in the
partitioned layout. The request count is independent of index population. An index
fork also follows the selected path. Cold paths and stale hosts add I/O.
Each journal serializes only its own publications. A local mutex spans
the upload and remote races within that journal may
require retransmission. Retry is capped at 16 attempts. This design does
not establish high distributed throughput or a universal write cost bound.

Reads of current state probe the next slot. Each journal holds at most
1,024 cached records. The journals divide a 16 MiB record budget per mount,
excluding map overhead. A full GC page shares 128 revisions across
nonempty journals and advances one vector cursor. It may fetch a
link for each cold revision, read and rewrite superseded objects and CAS
control twice. Tombstones and compacted slots still consume space.
Releasing a pin can replay history since that cut. Versioned buckets may
retain prior physical versions. Use an isolated test deployment until
latency, retention, memory and multi-host contention are characterized.

See [operating instructions](../how-to/live-branches.md) and
[acceptance criteria](../specs/live-branches/SPEC.md).

## Wide source layout

The opt-in `striped-v1:4096` layout uses the low twelve mixed shard hash
bits. The node ranks live writers once per journal and cached membership
view. Subscriptions and shard moves use the same placement key. A node
prefers its own pack journal. Pack collisions and shared metadata can
still cause competing publications.

Journal number divided by 128 selects a group. Each object name below
the group sorts by descending revision, then journal offset. The offsets
give each journal its own conditional creation key. A publisher does
not need to observe or advance the group's other journals.

A sweep retains the first revision seen per journal. If a group has
unseen journals after 24 pages, probe each missing journal from slot one
by exponential search and bisection up to the last listed revision.
All higher keys were covered during the sweep. Compaction must leave
every occupied slot present. A missed concurrent insertion ahead of a
page cursor can make a sample older than the end of its sweep. Each
component was current at some instant within the sweep. Equal vectors
across consecutive sweeps therefore give a common cut at their boundary.
The same control CAS fences GC. Constant traffic can exhaust retries.
A peer tip alone cannot certify this cut after a lost notification or a
publisher crash.

The wide control register reserves 256 KiB and carries a rotating GC
start position, keeping the first 128 busy journals from starving the
rest. A collector can safely use known occupied slots while it has a full
page. It refreshes discovery before reporting an incomplete page.
Discovery costs scale with journal depth skew up to a bounded probe
fallback. They are independent of the number of live leases. This trades
more expensive cold opens and less cache per journal for parallelism.
The 64-journal default and earlier layouts keep their physical keys.

## Optional coordination on a busy wide source

A wide source uses the transport view bound of 4,096 members for its
lease index, transport and discovery. The CLI resolves one node ID by
lease and requests a signed membership view from that process. The view
is a hint. The CLI authenticates replies to a fresh random round using
the same deployment configuration as the live source. Up to sixteen
calls are in flight per CLI. Peers keep one volatile round per mount.

1. Read control and sample the coordinator's known journal tips. SAMPLE
   asks peers for their locally published revisions. Take the maximum
   per journal as a lower bound L. All these slots existed before the
   pivot, immediately before the coordinator sends its first MARK.
2. MARK increments a volatile process-local epoch. Each writer samples
   it before each conditional creation and records the first successful
   revision for that epoch. An upload started earlier retains its old
   tag even if the acknowledgement arrives later. Writers never wait
   for a checkpoint, contact peers or issue an extra storage request.
3. REPORT returns those first creations. A signed receipt for L+1 proves
   that the journal was still at L at the pivot. Slots are contiguous
   and GC preserves occupied keys. Skip groups with complete proof.
   For the rest, scan reverse-ordered pages until the cursor passes
   the missing successors. Probe the exact successor when one journal
   remains or the page budget runs out.
4. Where a successor appeared during validation, ask for one more
   REPORT. Every occupied successor needs proof of creation after the
   pivot. Reject an ambiguous vector in full. The control CAS still
   fences collection and competing pins.

Only peer handlers serialize round changes. A new SAMPLE can supersede
a stalled round. Restart loses volatile evidence. Neither event can
make an earlier upload count as a later creation. The versioned RPC
avoids invoking the former publication hold on older servers.

This assumes trusted peers and exclusive ownership of the storage
prefix. No clock synchronization is needed. A publication between
SAMPLE and MARK, a lost acknowledgement or an omitted host can prevent
proof. Sustained traffic can starve a fork. The protocol prioritizes
uninterrupted writes and a single exact cut over guaranteed completion.

## Why a successful fork under continuous writes needs a different contract

Consider journals A and B sampled at (0, 0). Both advance to 1 between
the SAMPLE replies and receipt of MARK. In one execution A lands before
the pivot and B after it. In another, B lands first and A lands last.
The coordinator sees identical replies and occupied slots, yet the two
pivot vectors differ. Moving the pivot to another validation sweep
leaves the same race. A single mixed vector could even include a
manifest while omitting an earlier dependency in another journal.

[Aurora's log design](https://www.cs.purdue.edu/homes/bb/cs542-22Spr/readings/impl/sigmod-17-amazon-aurora-design.pdf#page=5)
tracks a durable prefix as part of publication. Its
[copy-on-write clones](https://docs.aws.amazon.com/AmazonRDS/latest/AuroraUserGuide/Aurora.Managing.Clone.html)
solve storage sharing. We already share immutable objects. Our missing
property is the ability to close a position across independent journals.

### Logical layout and its limits

The opt-in `logical-v1:4096` layout uses a bounded observation window.
Its contract differs from a globally closed timestamp, which would
require a stronger ordering service. Earlier layouts remain unchanged.

Each attempt stores the maximum of its journal root timestamp and local
Unix time in nanoseconds. The existing path traversal reads the root,
including after takeover. Add an eight-byte big-endian timestamp and an
eight-byte truncated SHA-256 checksum over revision, operation ID and
timestamp after the fixed 52-byte header. Preserve the original identity
prefix for GC and lost acknowledgements. No writer consults the branch
registry, sends a peer message or issues a timestamp request.

1. CAS a random reservation token, expiry and collection ceiling vector
   into control. Older GC work can only retire values superseded by the
   subsequent lower observation. New GC passes cap progress at those
   ceilings. Generation changes invalidate the cached opening sweep.
2. Discover lower revisions or reuse the opening tips for peer capture
   when control has stayed unchanged. Incorporate successful SAMPLE
   replies before choosing the target. The lower prefix is unconditional.
3. Use MARK and REPORT to skip a journal when its very next slot is
   proven to have started later. Otherwise discover a finite upper
   revision. Between these bounds binary search the nondecreasing
   timestamps for the last revision at or below the target. A single
   successor probe cannot bound this search when many slots changed.
   Each comparison reads only 68 header bytes.
4. Replace the reservation with the vector in one control CAS. Rebase
   over cursor advances only while the original token survives. A failed
   descriptor check releases the reservation. GC must remove an expired
   token in its fencing CAS before crossing the ceiling. An old process
   cannot finalize over the new generation.

There is no per-journal sentinel competing for the next publication.
The price is that this is a branch-specific vector. An upload started
before the target can land too late for its journal's upper observation.
A later branch can include it. The target alone cannot recreate the cut.
Cross-host clock skew can reorder dependencies between journals. This
mode cannot certify a globally serializable snapshot under arbitrary
clock skew. It does not implement the closed-time promise described by
[CockroachDB](https://www.cockroachlabs.com/blog/follower-reads-stale-data/).

Progress requires fair access to control, a free registry entry, working
storage and completion within the 30-minute reservation. The initial
CAS can retry under concurrent management. Once admitted, newer source
traffic cannot extend the finite search or the GC backlog below the
ceiling. A stalled coordinator can delay reclamation past the ceiling
until expiry. No timer polls idle journals.

### Clock-independent publication order

The opt-in `--global --via` command on a logical source keeps the GC
reservation but replaces the timestamp search with a proof about
publication attempts. It requires trusted nodes and authenticated RPCs.
No durable layout change or permanent leader is required.

1. Pick one live seed incarnation and a fresh 128-bit round ID. The
   seed initializes one false bit. Arm peers from its current membership
   view and merge their already published revisions with the lower
   sweep. The coordinator waits for this fanout before flipping the bit.
   Each observer generates a random 128-bit window identifier. Only
   identifiers in valid ARM replies received before the flip can
   contribute later REPORT evidence. A timed-out ARM may still execute
   after the flip. Treating that peer's earlier attempts as pre-flip
   could otherwise include a write whose prerequisite was excluded.
   A restarted observer receives a new identifier.
2. During observation a publisher reads the bit after tracing its
   predecessor and before its conditional creation. Only the true
   answer may be cached. A retry after losing the slot samples again.
   The seed changes the bit once, independently of publication volume.
   Local round serials distinguish uploads already running at arm time.
3. For each journal take the greatest confirmed before revision L.
   Accept a journal if its successor was absent after the flip or a
   successful attempt observed true before creating L+1. Contiguous
   permanent slot keys exclude intervening creations. A second report
   can resolve attempts which completed during validation. Reject the
   entire vector if any changed journal still lacks proof.
4. Conditionally exchange the reservation for the pin. The resulting
   vector survives all peer restarts. On error release the observers
   and reservation. If cleanup is lost the first subsequent publication
   after 30 seconds abandons an unresolved observer. A failed decision
   call disables further probes on that process for this round.

Every included publication up to L either finished before the flip or
started its successful attempt before the flip. Earlier slots must
already exist when that attempt traces its root. Every excluded
publication either started after the flip or was still incomplete
at the post-flip observation. Consequently an excluded publication
cannot have completed before an included attempt began. The cut
respects causal dependencies between published operations, including
across journals. It does not provide multi-operation transactions or
identify a single physical S3 completion instant. A slow pre-flip
attempt may land after a faster post-flip attempt on another journal.

The availability cost is explicit. A missed writer, missing receipt,
network partition or auth clock-window failure can reject a fork.
Writers never wait for the fleet or a branch pin. Remote writers can
pay one synchronous decision RPC per attempt while armed until the
flip is observed. This can raise write latency. The seed can become a
hot read endpoint. The protocol adds no journal requests to a write.
Transport secret refresh and setup have separate costs. An unavailable
seed cannot authorize fallback to a clock-derived cut.

### Cost and availability review

These are design options. Only the window identifier check above is
implemented as part of this review.

| Cost or constraint | What can be reduced | What must remain true |
| --- | --- | --- |
| Synchronous decision read while holding a journal writer lock | Batch attempts already waiting on a host when the probe is dispatched. Start the probe after fixing the predecessor and overlap it with header preparation. Measure the queue behind the first writer. | A false reply covers only attempts already in the batch. Never give an earlier false reply to a later arrival. Retag every rebase. |
| Seed throughput | Bound concurrent probes per host, reserve separate RPC capacity, send the flip promptly and cache true. | A replacement seed must start a fresh round after an uncertain flip. An independent second seed cannot answer for that round. |
| Fanout across all roles | Contact active publishers first. Use hints from membership to prioritize, including any metadata and merge publishers. Use bounded parallelism and aggregate sparse replies. | A stale view can omit a publisher. Validate unresolved successors in storage and reject missing proof. Never treat absent peers as idle. |
| Clock skew | Use the global decision for ordering. Keep the existing signed transport checks. | Large clock offsets may still make authentication fail. Timeouts and reservation expiry affect availability. |
| Lost evidence and source churn | Reuse a proven cut across control conflicts, bound retry loops with jitter and a deadline, then retry with a new round and refreshed membership. | A lost receipt cannot be inferred from a successful PUT alone. The branch may have to fail while writes continue. |
| Cold discovery | Delegate a fork to a warm source mount. Reuse its lower bounds only under the existing generation check. Use targeted successor checks when few journals remain uncertain. | A stale upper bound can omit an earlier dependency. If the lower bound moves during a second report, revalidate the new successor or retain the full upper observation. |
| Single-index scope | Derive the shard journals from a validated descriptor and track dependency journals for shared packs. Consider using a sparse scoped pin. | Pack placement follows producer IDs. The index name alone cannot identify all required journals. Keep the full vector until the dependency set is proven complete. |
| One capture and a small registry | Share one vector across simultaneous compatible branch requests. Store immutable vectors separately and retain compact references under CAS. | Budget for additional branch or GC reads, crash cleanup, independent child lifetimes and the pin-versus-deletion fence. |
| Temporary GC ceiling and retirement replay | Move cleanup fanout off the pin path after safely retaining the proof. Renew a shorter reservation during long captures. Track deferred reclamation in bounded pages. | Every finalizer must still own the durable reservation. Expiry must fence a delayed finalizer before reclaiming data. Renewal costs branch-only requests. |
| Physical versus causal time | Use existing exact mode for physical snapshots when a retry is acceptable. Try a passive proof first on quiet sources, then start a fresh coordinated cut if needed. | A causal branch can include a slow earlier attempt that lands after a faster excluded attempt. No timestamp fallback can certify physical completion order under arbitrary skew. |

#### Scale estimates and qualification

At 4,096 members, ARM, REPORT and FINISH take 12,288 peer calls plus
BEGIN and FLIP. A second REPORT raises the total from 12,290 to 16,386
before discovery and decision reads. Fanout uses 16 workers, so each
phase can take 256 waves. A one-second timeout per wave can outlast
the 30-second observer lifetime. The seed shares a 65,536-entry
authentication replay budget with other traffic. Measure rejection and
timeout rates before increasing parallelism.

With four decimal digits per revision, a dense 4,096-entry vector takes
20,479 bytes before names. The 256 KiB control limit reserves 86,016
bytes for a full-width cursor including separators and newline. This
leaves room for roughly eight such live vectors with short names and
little retired history. Larger counters, permanent retired names and
scope strings reduce capacity. One global fork at a time holds a
reservation. Both admission and finalization currently retry CAS
conflicts without an explicit attempt budget.

Benchmark actual hosts at increasing concurrency, including idle
readers, skewed journal activity, lost replies, GC contention, restarts
and partial proof. Measure write p99 against branching disabled, end-to-end
fork latency, retry rate, seed load, observer lifetime, GC debt and
all requests from CLI start through pin. Require unchanged normal
write request counts, no inconsistent cut, and the repository's
five-percent write p99 budget before considering default enablement.

## Proposed recoverable logical branch lifecycle

Use a permanently unique name per source as the request key. Store the
scope and global flag in an @ record beside the reservation in the same
conditional update. A successful update replaces the reservation with
the immutable cut and a ! record for expiry, drain state and mount IDs.
Earlier readers reject these records. Keep the new format opt-in on fresh
logical sources. No publication writes to this register.

A mount adds a random ID by conditional update before it can serve. Its
local grant starts before that update. On use after 15 seconds it reads
the register and refuses a late renewal or a closed branch. Storage calls
retain the mount through completion. Shutdown prevents new admissions
before releasing the ID. Closing admission and recording the last release
use the same register as the pin and GC cursor. The final release rewinds
the cursor. A durable purge flag lets a janitor resume private cleanup.
A failed deletion leaves the prefix eligible for another bounded pass.

Mounting and draining each cost one read and one conditional write without
contention. An active mount checks the register once per grant on demand.
A status page costs one register read after open. A purge page lists one
retired prefix and deletes a batch when nonempty. Finishing purge adds
one conditional update. Failed attempts are metered separately.

Each registered mount consumes another 33 bytes before encoding overhead
in the 256 KiB control register. This limits total simultaneous mounts.
Time alone cannot prove safety under arbitrary suspension, so a lost
session retains a pin by default. A source operator who can enforce an
upper bound on I/O, scheduling pauses and relative clock rate error
can configure serverless.janitor.branch_drain_seconds. Each janitor
starts a monotonic timer on observing durable closure. New grants cannot
begin after closure. A racing renewal starts its grant before the read.
Wait a full grant plus the configured bound before checking closure again
and removing the remaining mount IDs and pin in one conditional update.
A restart discards elapsed time. Conflicts retain protection. No wall
clock comparison across hosts authorizes release. A storage session
does not establish identity or replace cross-deployment authorization.

## Proposed source authorization barrier

> Superseded by [ADR 0216](0216-detached-branch-security.md): branches carry
> their own security from the cut; the gateway, its fence, supervision,
> receipts and recovery described here are removed.

Use a separate bounded conditional register beside the source marker for
exact grants, unique per-request tickets and a policy fence. Reuse the
existing metered object store. This keeps both normal source publication
and branch capture independent of authorization traffic. Registration
precedes the fresh source policy read. The successful conditional update
orders it against permission changes even during gateway joins. A gateway
holds the ticket until the handler and HTTP response have finished.
Every buffered write or flush checks the register. While requests are
active one watcher per gateway checks for closure once per
`serverless.branch.cancellation_poll_millis` (default 1000 ms) plus read
time and interrupts sockets. Capture the active requests before reading
so a delayed response cannot cancel new admissions. Blocked branch socket
calls check cancellation at intervals of at most 100 ms under the original
transfer budget. Process scheduling and storage delays add to these times.

Source policy writers acquire an exclusive random owner ID, drain prior
tickets, then invoke the handler. Only that ID may reopen admission.
An ACL update replaces the grant and marks the register draining in one
CAS. Its final outstanding ticket reopens admission. When completion
cannot be established the operation must not claim a successful drain.
A cancelled handler can still finish work already started. In particular,
a dropped connection does not roll back a committed write.

Without contention an ACL edit on an idle deployment costs one GET and
one conditional PUT. Registration and release each cost one GET and one
conditional PUT per secured branch request. Additional reads include
current identity, policy, descriptors, output checks and active watches.
No idle polling or per-index registration is necessary. A 64 KiB page
limits active grants and tickets per source. Node callers reserve three
page lengths before editing. A full register or exhausted request pool
refuses work. This is a conservative limit for occasional test traffic.
The register serializes branch admissions, so large branch request rates
need separate qualification. There is no hard guarantee of a cancellation
deadline during a network partition, and a lost gateway can block
acknowledgement indefinitely. Storage expiry cannot authorize a policy
acknowledgement. Buffered protocol frontends require their own final
output confirmation before they can be supported.

### Revision for shared registrations and TLS

This supersedes the per-request cost and frontend restrictions above.
Overlapping operations on one gateway share a durable ticket. Each checks
its own grant. Registration and final release each cost one GET and one
conditional PUT without contention. An overlapping admission reads the
page once. Identity, policy, descriptors, output checks and watches add
reads. TLS connections hold a ticket through driver teardown, including
idle keepalive. HTTP/2 cancellation closes every stream on the connection.

Route new grants to SHA-256-derived exact keys around half capacity.
A permanent marker prevents inline duplicates. External grants add one
GET on admission. An external change acquires an exclusive owner, updates
one byte by generation and releases the owner, six calls uncontended
without readers. Zero retains a tombstone. The 64 KiB page still limits
active gateways and serializes joins and exits.

Retry failed releases with bounded local state and backoff. A crash can
still strand an owner or registration. Neither elapsed time nor a storage
lease proves the final transport stopped sending. Test throughput and
partition recovery on the target fleet before production enablement.

### Operational recovery and local invalidation

The current implementation supersedes the half-page threshold and
registration on handshake. A 128-bit random registration uses unpadded
base64 and occupies 24 bytes with its prefix and newline. Start spilling
grants around 4 KiB. This trades an extra exact grant read for predictable
capacity in the bounded 64 KiB page. A check joins a pending read only
before it starts. No authorization answer survives as a timed cache.

Bind TLS output by the endpoint from the trusted preface. Forwarded
identity addresses are irrelevant to this binding. Reject duplicate live
endpoints. Retain a ticket after the first authorized operation until the
driver drops. Independent limits prevent idle sockets consuming the HTTP
operation allowance. A token deadline affects one transport. An active
policy drain still closes every registered transport.

A stopped process can strand a registration. An offline operator may
finish a draining generation only after independently fencing all gateways.
An ordinary timeout cannot supply this evidence. A single conditional
write removes the outstanding registrations and preserves grants. An
exclusive owner or changed generation causes refusal. No automatic
expiry can guarantee a partitioned emitter has stopped.

At the local delete callback, invalidate cached routes and pending
incarnation checks before cleanup. Only the removed UUID's local slots
are failed and released. A delayed cache fill carries the old stripe
revision and cannot restore the removed descriptor. This costs no storage
requests. Other nodes still rely on existing confirmation windows.

### Paged registration and confirmed process exit

A conditional update publishes a random directory identity and page count
in the existing barrier before anyone writes a page. Keep the root fast
path for small fleets. Charge one reservation per simultaneous page.
Read the root again and check grants after publishing a paged registration.
A writer closes admission before scanning. A join behind the scan either
sees a closed barrier or starts authorization against the reopened policy.
A helper reopens only the exact drained root generation. Offline fencing
detaches the directory. Old retries address only the abandoned namespace.

Use an opt-in parent with a random incarnation and an OS child handle.
After wait succeeds, advance even unchanged page generations to exclude
delayed registration CAS operations. Retire only that incarnation's
mounts, tickets and owner. A machine outage can destroy the parent too.
A heartbeat or storage lease cannot prove that buffered output stopped.
Keep this case closed. No process can release a peer on suspicion alone.

Serialize supervised security and settings register changes under their
existing exclusive owner. Before each target CAS, conditionally write
the owner, target, expected generation and proposed bytes into one
reusable control register. Resolve the previous entry before reuse,
release or recovery. An unchanged target accepts the pending CAS exactly
once. A changed generation excludes any delayed original. Protect this
slot like source policy data. It can retain the latest change until reuse.
A crash can commit a pending change even when the caller received no
reply. Multi-register requests retain their existing partial-update
semantics. Gateways invalidate user and tenant caches on each admission
before reading the source, even if a directory root update was interrupted.
Recovery and policy changes cost additional requests. Ordinary data
publications have no new store operations or barrier reads.

Use homogeneous new deployments. Older readers cannot interpret tagged
owners or drain paged registrations. Existing limits on the branch
catalog, concurrent mount sessions and per-host resources remain.

### Reboot and permanent termination evidence

Store a Linux boot UUID and random scope in one conditional register for
each immutable platform host and source deployment. Append the scope to
the process nonce on supervised registrations, policy owners and mounts.
A successful child wait matches the complete identity. A changed boot on
the same exclusive machine matches only the previous scope. A repeat
launch on the same boot retains the scope. A restart alone proves nothing.

Leave the previous scope discoverable until cleanup completes. Remove
only matching sessions and close a retired branch when its last session
goes away. CAS the observed host generation after cleanup. A losing
helper retries from durable state. Delayed cleanups can only select the
old random scope. No child starts before enrollment succeeds.

For permanent loss require a deployment-scoped immutable receipt written
by a trusted platform controller upon irreversible termination. The
object's presence is meaningful only under exclusive controller write
permissions. Recovery checks the object and installs a permanent tombstone
after cleanup, including when termination overtakes first enrollment.
The platform must bind a host ID to one non-resumable machine lifetime.
There is no way for peers or S3 timeouts alone to prove an isolated
machine has stopped output. Prefer unavailable admission in that case.
This costs control requests at startup and termination, with no time
service, membership polling or per-publication coordination.

### Peer completion of external grants

Make overflow grants finishable by any peer. Replace the exclusive
grant writer with a durable transition in the admission root. Save the
target digest, expected register generation and permission in the CAS
that closes admission. Read the expected generation against the open
root before that CAS. A racing edit changes the root generation.

The original and every helper attempt exactly the recorded mutation.
On conflict, confirm the expected generation was superseded and the
permission matches. Reopen or drain only by CAS on the observed root.
A delayed helper therefore cannot undo a newer revocation or clear an
unrelated fence. Conflicting acknowledgements remain errors. A new
admission can also finish a wait after confirming an empty closed directory.
No extra calls occur on ordinary publications or idle indices.

This is a proof about the remaining work, independent of process death.
There is no corresponding conditional S3 operation for a socket send.
Keep positive termination evidence for lost emitters, mount retirement
and exclusive source policy handlers. Neither peer silence nor an expired
S3 heartbeat excludes a paused sender. This supersedes the earlier use
of a supervised redo entry for an external branch grant.

### Conditional takeover of supervised source policy writers

For new deployments we supersede the exit requirement above for supervised
source policy writers. Gateway output still needs positive acknowledgement
or termination. A peer cannot infer death from elapsed time.

Bind exactly one handler to a unique `!p` owner after the gateway drain.
Read the redo generation before checking that owner. Validate nonzero
target generations against the current marker to exclude future CAS
operations. Record one conditional write before issuing it. Resolve the
prior proposal before reusing the slot. A peer changes the owner to `?p`,
resolves the recorded CAS, confirms the recovering owner and conditionally
seals the observed slot generation. A concurrent proposal either loses to
the seal or forces another resolution. Once sealed, a delayed target CAS
cannot succeed against its consumed generation. A delayed helper cannot
seal a successor's proposal. Reopen by root CAS only after checking the
gateway directory. Another peer can resume any abandoned recovery.

This costs extra register operations on administrative policy edits.
No ordinary index publication consults the slot. Recovery can interrupt
a slow handler, commit a prefix of its edits and leave unreferenced
immutable data after ambiguous writes. Avoid deleting potentially live
content. Branch gateways invalidate source security caches on admission,
including when a recovered shard update missed its directory notification.
Require homogeneous peers and monotonic register generations without
deletion or reset. Legacy owners remain ineligible.

## Amortizing discovery and metadata reads

A background collector can safely underestimate backlog. It reads the
control register and fences compaction as before. Locally observed tips
only limit how much work it attempts. Every 128th active pass refreshes
the wide journals. No timer wakes an idle index. An abandoned remote
suffix may therefore persist until more activity, manual collection or
restart. Keep occupied receipts to reject delayed creates.

A cached predecessor link can replace a range read during unscoped
background compaction. Verify old slots after control changes and on
manual passes. Evict the link before replacement. The identity and
predecessor stay unchanged even if another collector wins.

A child can mount from the control vector alone. Its source lookups
still probe successors, and the deferred handle cannot reuse an opening
sweep as checkpoint evidence. For a single quiet journal hidden by a
truncated LIST, verify a sampled lower bound by HEAD and check the next
slot within the page bound. Resume discovery on a miss. Startup recovery
and the initial source sweep remain independent of peer availability.

For small source metadata, cache only fully delivered values or complete
local register encodings. A weak reference identifies the precise record
returned by a fresh lookup. Eviction or a different record forces a miss.
A cached value never authorizes a request or replaces the tip check.

## Optional peer polling for cancellation

> Superseded by [ADR 0216](0216-detached-branch-security.md): branches carry
> their own security from the cut; the gateway, its fence, supervision,
> receipts and recovery described here are removed.

Use the existing signed checkpoint channel and source deployment
identity. Each poll binds a fresh random challenge to the exact inline
ticket. Require the expected peer identity, authenticated opcode,
echo and a single verdict byte. The gateway waits up to 25 ms for
its worker, including signing and key lookup. Discard a late reply,
a changed registration or a malformed answer and check S3 directly.
Cancel on a negative verdict or failed authoritative check. A peer
cannot release tickets, acknowledge output or grant access.

Serve overlapping checks from a shared page only if all callers
joined before the GET started. Seal each batch before storage I/O.
Check each registration and grant separately. The source still waits
for output acknowledgements, and final gateway output checks remain
direct. Revocation completion can wait for a stalled transport.

## Post-refresh reads and receipt retention

A new pack upload can populate a fixed buffer without rereading the
source. Clear the buffer on rewind and bind it only after publication
and an exact length match. A reader can also fill it from bytes already
in the tree header response. Match the current record by allocation
identity under a weak reference. Require a fresh source lookup before
serving any range. A concurrent reader owns its buffer through delivery,
so a colliding write skips caching. A single separately charged descriptor
per journal prevents a busy manifest from repeatedly evicting that leaf.

The optional `logical-retained-v1:4096` layout preserves small metadata
as the original occupied record. A conditional create on a deleted slot
could succeed for an arbitrarily late writer. A separate summary object
cannot fence that create. Retention removes the replacement PUT without
changing publication, ordering or retry semantics. It retains metadata bytes until explicit conversion, so provisioning must explicitly select it.
A cached eligible predecessor needs no destructive work. If the page
contains no destructive work, the cursor CAS alone is sufficient. A cold
collector checks eligibility during the existing identity GET. Only a destructive pass requires a preliminary fence. Large or ineligible records keep
their original pin and compaction protocol.

## Reclaiming retained metadata

The guard against a delayed publication is the conditional create at
the exact physical key. Consider a writer that pauses before creating
slot N. Another host fills N and N+1, superseding N. If GC deletes N,
the first writer can successfully create N and answer success for a
publication missing from the live history. A control watermark or a
peer message cannot change the result of that pending create.

Keep the occupied 32-byte receipt. Stop retaining metadata by changing
the layout marker and resetting all cursors in a single conditional
control write. A collector holding the old policy cannot commit a
cursor over this change. Capture the upper limits once so continuing
publications do not extend the administrative run. A new checkpoint
reservation interrupts that run, and the next run resumes at durable
cursors. Existing pins continue to protect their cuts.

One cursor update covers up to 2,048 background publications.
A pass saves a fence only before its first destructive replacement.
Each batch visits the journal vector once to schedule nonempty lanes,
then rotates that queue. The link cache covers only the most recent
64 positions in the current lane and batch. It cannot supply evidence
for another pass. Replaying a failed pass may incur more reads. There
is no new store operation in the writer.

### Optional native version history

New sources can select `versioned-v1:4096`. Each journal owns a single
key. Its first PUT uses If-None-Match and successors use If-Match with
the root ETag. Each publication carries fresh random operation identity,
the next revision, a checksummed path and sibling version IDs. The new
ETag and version ID come from the upload response. A retry after a lost
acknowledgement must find that operation identity at that revision.
Missing proof returns an error. The current version is never deleted.

The capture reservation must precede a fresh lower sweep, even when
peers have reported positions. The collector reads the authoritative
control register after proving each batch of supersessions. An earlier
reservation or pin protects its interval. A later reservation samples
a head at least as new as the superseding version. Wall time alone
cannot release a reservation. Recovering an abandoned reservation takes
one exceptional control CAS to displace its delayed finalizer. Object
age checks use the exact leaf version, independent of journal activity. A scoped pin conservatively protects
every path at its cut because traversing another index can be necessary.

The collector remembers up to 32 hints per lane. Recovery enumerates
history newest first in 128-version pages with one table of up to
8,192 logical keys. Overflow uses tree lookup. A sticky checksummed
flag allows insert-only journals to skip recovery. Stale workers can
repeat an exact version DELETE safely. There is no receipt, GC cursor
PUT or deletion of the journal head. Current leaves, including logical
deletion markers, remain in the tree. Retired branch names and control
history have their own retention rules.

The trade is larger path headers, recovery scans and potentially long
historical lookups. A 128 KiB header cap rejects oversized publications.
Never suspend versioning, expire journal versions or rewrite the heads
outside this protocol. This is an opt-in format with no in-place upgrade.

### Cross-journal capture under skew

An independently stamped pack can be omitted even when a dependent
manifest is included. For all logical layouts, including native
versioning, use timestamp selection only after confirming the absence
of other occupied lanes through the upper sample. A common pivot
proved by equal bounds or first-successor witnesses still works.
Otherwise require a stable upper vector on a further sweep across
journals. Return conflict on continuing ambiguity, including automatic
creation retries. This supersedes the earlier plain timestamp progress
assumption. Use the authenticated global decision for busy deployments.

## Independent review, 2026-12-15

Two independent reviews agreed this ADR stays Proposed. Reasons:

- It reads as a revision log: later sections supersede earlier ones and
  some sections are options marked not implemented. It should be split
  into a short record of what is built and a design note for the options.
- It calls itself unqualified for production until latency, retention,
  memory and multi-host contention are measured (AC-19).
- Admission and finalization retry CAS conflicts with no attempt budget.
- `serverless.janitor.branch_drain_seconds` releases pins after a time
  bound, which is close to a lease. It is off by default.
- Armed writers pay a synchronous call per attempt; write p99 is not
  measured against the 5% budget.
- It does not state its relation to ADR 0215.

Applied with the review: the cancellation relay peer, poll period and
gateway operation cap are node settings
(`serverless.branch.cancellation_peer`, `..._poll_millis` default 1000,
`serverless.branch.gateway_max_operations`); both reviews chose 1000 ms
over 50 ms (3,600 GETs an hour for a busy gateway instead of 72,000).
TLS output is woken on cancellation instead of polled every 10 ms. A
request joining a registration reuses the source index check for one
second; the security configuration is still read on every admission.
