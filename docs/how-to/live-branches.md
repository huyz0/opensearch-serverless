# Fork a running deployment

Use this experimental mode for a **new, dedicated source prefix**. Hosts
share an S3 bucket and prefix. Each process can restart without local
state. Reserve the source prefix and `live-child-v1/` exclusively for these
nodes. Exclude them from external deletion, expiration and independent
compaction. Use a strongly consistent store with conditional object
creation and register swaps. See [the design](../adr/0213-live-branch-catalog.md).

Existing direct deployments have no history catalog. This mode refuses
to initialize over existing objects. There is no online import of legacy
deployments. See [offline forks](branch.md) for that layout.

## Provision once

Build with reader, writer and coordinator. Set the usual store variables.
The examples use PowerShell.

```powershell
$env:OSS_BRANCH_CATALOG = 'production/'
$env:OSS_BASE = 'production/'
$env:OSS_NODE_ID = 'prod-1'
oss-node branch init-live production/
oss-node
```

Check initialization succeeded before starting any nodes. Initialization
checks the prefix for one existing key and reserves it with a binding
marker. Never run legacy clients or independent cleanup against this prefix.
Set OSS_BRANCH_CATALOG to that prefix on every source and child host.

The default layout uses 64 stable publication partitions. To provision
a fresh prefix for a larger fleet, use this initialization command once
in place of the one above.

```powershell
oss-node branch init-live production/ --wide
```

The experimental wide layout supports 4,096 independent journals.
It groups 128 journals under each of 32 prefixes. This is a capacity
choice at provisioning. An existing prefix cannot be widened in place.
No host needs a partition count in its configuration.

### Logical time for sustained publication

To use logical time, initialize a **fresh prefix** with the following
command. Use the same fork commands below for either scope.

```powershell
oss-node branch init-live production/ --logical
```

This layout has 4,096 journals. A publication stores a timestamp in
its existing PUT. A plain fork uses timestamps only when all other
journals are proven empty. A cross-journal fork needs a common boundary
proved by the peer evidence or by stable journal positions. If a sweep
finds an ambiguous change, the coordinator checks another bounded sweep
and returns a retryable conflict if it still cannot certify the cut.

Use `--global --via SEED` under continuous multi-journal writes. This
also applies to versioned journals. A plain fork can need extra LISTs
and head reads, including during an automatic retry. No publication
waits for a fork. The logical layout does not offer arbitrary historical
reads.

One logical fork at a time reserves the catalog for up to 30 minutes.
GC can continue up to the reserved positions. A competing fork returns
a conflict. After coordinator loss, a subsequent fork can replace the
reservation at expiry. Check branch existence after an ambiguous response.
Storage availability, a valid descriptor, free registry space and fair
control CAS access are required.

Start each additional host with the same bucket and source prefix, a unique node ID, and the
usual cluster discovery settings. Writers may join, leave and restart
with new IDs. Every node uses the live ingest leases it already holds.
No writer roster, catalog update or index scan is needed on a membership
change. Cluster membership controls assignment. Infrastructure still
controls how many processes run.

The partitioned layout enables hand-back of busy shards after a join by
default. An explicit `serverless.placement.hand_back.enabled` setting wins.
When disabled, busy shards can remain on the old owner and contend with
the new owner of their partition. Older single-journal and `--writers`
deployments retain their original placement. Changing the durable layout
of an existing prefix in place is unsupported.

## Fork while the source serves traffic

In another shell with the same catalog and store configuration, run either
or both commands.

```powershell
oss-node branch create staging --live-base production/
oss-node branch create dev --live-base production/ --index logs
```

For a busy wide source, add `--via` with the ID of one current source
node. Run from a host that can reach the source transport addresses.
The seed supplies its membership view. Use a current binary on every
source host. Wide sources accept up to 4,096 members including readers
and coordinators. Other sources retain the 1,024-member limit.

```powershell
oss-node branch create staging-hot --live-base production/ --via prod-1
oss-node branch create dev-hot --live-base production/ --index logs --via prod-1
```

### Clock-independent global branches

On a source initialized with `--logical`, request a causal cut explicitly.
Upgrade the CLI and all source nodes together. Global reports must include
the observer identifier acknowledged before the flip. Older peers cannot
supply that proof.

```powershell
oss-node branch create staging --live-base production/ --global --via prod-1
oss-node branch create dev --live-base production/ --index logs --global --via prod-1
```

A successful cut includes predecessors of included publications even
when writer timestamps disagree. An upload overlapping the decision
can be included if its attempt began earlier. For an exact physical
S3 instant, use the original `--wide` protocol.

The seed answers a signed yes/no question during the short interval
before the decision reaches each host. A writer may incur one peer
round trip per attempt in that interval. The decision read has a 50 ms
transport deadline. A failed read leaves the write free to proceed
and disables further probes on that host for the round. The branch
can return a conflict if it cannot prove the boundary. Retry with a
current seed. Clock skew outside the transport authentication window
can prevent participation. There is no automatic fallback to timestamps.

Source writes continue during every round, even if the CLI disappears.
Peers report successful publications before and after a shared cut.
On the exact wide layout a write between sampling and marking, a missing peer or a concurrent
GC fence can leave the cut unproven. Retry a conflict from a fresh view.
Sustained traffic can prevent a fork from completing.

A fork captures **published commits**. A refresh can be visible through a
writer overlay before its manifest is published. WAL-only data, in-flight
uploads outside the selected cut and later commits stay on the source. The compatibility flush
endpoint does not force publication. An index fork accepts one concrete
standalone index and keeps its original name. Retry a conflicting create
after checking the descriptor or branch name.

Start each child on its own addresses with fresh node IDs, separate caches
and its own access configuration. For example, start the single-index child
from the second shell.

```powershell
$env:OSS_BASE = ''
$env:OSS_BRANCH = 'dev'
$env:OSS_NODE_ID = 'dev-1'
$env:OSS_HTTP_ADDR = '127.0.0.1:9201'
$env:OSS_TRANSPORT_ADDR = '127.0.0.1:9301'
oss-node
```

Read and write `logs` on port 9201. Use `OSS_BRANCH=staging` on separate
ports for the cluster fork. It inherits published index descriptors, aliases,
bucket state, templates and cluster settings. Membership, leases, WAL,
credentials and background work queues stay independent. A branch is
not a tenant security boundary. Forking from a child is unsupported.

## Retire and collect

Stop all processes for the child being dropped. Keep the source online.
Drop releases its historical pin permanently. Purge retires child-local
objects and reserves the name against reuse. Neither operation stops an
already running child.

```powershell
oss-node branch drop dev
oss-node branch purge dev
oss-node branch gc
```

A source janitor with deletion enabled processes up to 16 pages per
tick after local publication or discovery of a backlog at startup. There
is no idle polling. After a remote drop on an idle source, run the GC
command repeatedly until it reports fewer than 128 examined revisions.
A failed pass resumes from the durable cursor. Retiring a branch can
require revisiting revisions published since its cut. Purge deletes
the stopped child's private keys in batches of 128.

### Branch registry capacity

The branch registry is one register of at most 64 KiB, or 256 KiB in the
wide layout. Every branch name ever created stays in it after drop and
purge, so that a delayed write can never resurrect a retired child. A
retired branch costs about 30 bytes plus twice its name, so a source
can create on the order of 1,000 branches with 16-character names in
its lifetime. Creating one past the limit fails with "branch registry
full".

`oss-node branch status` ends with a `branch registry` line giving the
bytes used, the limit and the number of retired names. Watch it on any
source that creates branches automatically, such as one per test run.
Reuse a small set of long-lived branch names per pipeline rather than a
new name per run, and provision a new source before the registry fills.

### Lost mounts keep their pins

A mount whose process is lost keeps its pin, and with it every source
revision the branch can read, until its host is recovered or proven
terminated (see the recovery sections below). Nothing expires it on a
timer, because a paused process could still write. A forgotten branch
therefore grows source storage without bound. List branches with
`oss-node branch status` and drop the ones no longer needed.

## Request costs

A logical fork uses three control requests on the uncontended path. It
reads the register, reserves the interval and replaces the reservation
with a pin. With full peer proof and an unchanged opening generation,
these were the only fork requests after open on the 10M emulator run.
Otherwise budget up to two discovery sweeps plus binary searches over
changed journal intervals using 68-byte range reads. A scoped fork also
validates its descriptor. The CLI pays for opening the source, peer
setup and any retries separately.

With `--global`, a fully witnessed cluster fork used three control
requests after opening in the emulator. An incomplete set of receipts
can require journal discovery. The seed handles two direct control calls,
one arm, one or two reports and one cleanup fanout across the peer view,
plus decision reads from active hosts. No writer consults a global
publication counter.

For a wide source without `--via`, each sweep reads at least 32 LIST pages. A fork
after open uses two matching sweeps and a control read and swap. The
minimum is 66 requests when all groups fit in their first pages. Uneven
depths cost additional LISTs and sometimes HEADs. Each group reads at
most 24 pages before probing unobserved journals by slot number.
With 10 million ascending descriptors on the emulator, the cluster fork
used 1,102 requests after open and the single-index fork used 1,117.
Opening a wide source costs one sweep and a control read. A CLI invocation
opens the source before forking. The 256 KiB wide control register limits
how many branch vectors fit. Journal cache space is 4 KiB per journal
before map overhead. Cold paths can add reads.

A steady stream of concurrent publications can prevent matching sweeps.
After eight unsuccessful comparisons the operation returns a conflict
and leaves no pin. This layout is experimental for that reason.

With `--via`, the CLI reads a seed lease and requests a signed membership
view. Three peer rounds collect evidence, with one additional report if
journals advance during validation. Groups with complete proof need no
LIST. At ten million descriptors the emulator measured 495 requests
after open with 1,024 concurrent publications, and just the control GET
and conditional PUT with all 4,096 successors witnessed. These cluster
fork counts exclude writes, peer discovery, cold transport secrets,
retries and GC. The CLI still pays for opening the source. The tests
simulated peer replies in process.

Opening a default partitioned source uses a control GET and 64 one-key LISTs.
After open, a first-attempt cluster fork takes 129 requests including
64 one-key LISTs, 63 HEADs, a control read and a conditional write. A scoped fork
also resolves a descriptor. Direct source reads probe for a newer revision
and may fetch uncached paths. A warm uncontended publication takes one
conditional PUT. Standalone shards placed on separate journals can publish
concurrently. Cold paths, takeovers, buckets, shared metadata, colliding node packs and changes
in fleet membership can still cause reads or retries. If several journals
keep moving, a fork may return a conflict after eight attempts. Retry the
fork while leaving the source online. GC has separate reads
and writes. See [emulator evidence](../specs/live-branches/VERIFIED.md).

## Recoverable logical branches

Use a fresh logical deployment for this opt-in preview. Keep it in an
isolated environment. Use the secured TLS listener for remote clients.
Do not expose production data to a less trusted test environment.

Run these commands with OSS_BRANCH_CATALOG set to main/ and replace
source with a live seed node ID. Use a different name for each test.
The expiration argument is an absolute Unix time in seconds.

~~~powershell
oss-node branch create stage --live-base main/ --recoverable --via source --global
oss-node branch create preview --live-base main/ --recoverable --index logs --via source --global
oss-node branch status
oss-node branch status --after preview
oss-node branch expire stage 1893456000
oss-node branch drop preview
oss-node branch gc
~~~

The deployment and permanently reserved branch name identify the request.
Repeat the same creation command after a lost response. An existing pin
preserves the original cut. Changing the scope or switching between
global and timestamp capture fails. A fresh attempt after an abandoned
reservation can include later published commits. WAL-only writes remain
outside the cut. Without --global an unproven cross-journal boundary returns a conflict.

The source janitor retries abandoned captures after their reservation
expires. It discovers them on startup or during collection. Enable the
source janitor with deletion permitted. A fully idle remote source can
miss a new request until collection or restart. Run the creation command
again to retry directly. The status command reports up to 128 names in
order. Continue with --after and the last name. Expiration zero means
there is no scheduled deadline. A deadline may only move earlier.

Drop closes new mounts. Existing managed storage sessions renew on use
and may continue for up to their current 15-second grant. HTTP admission
and buffered writes check the session. Stop the child to drain it. A
retiring branch retains shared objects until its last registered mount
drains. The collector removes up to 128 private keys per pass and resumes
after restart. Purge can repeat the cleanup of a retired prefix.

By default a lost mount can keep a pin indefinitely. Do not manually
remove the pin. If your platform guarantees a hard upper bound on time
from grant expiry through the last storage effect, set the source cluster
setting serverless.janitor.branch_drain_seconds to that many seconds
and restart the source nodes. Include suspension, buffered retries,
delayed writes and clock rate error. Zero disables forced release.
A client socket timeout alone is insufficient. If the bound is exceeded,
cleanup can race outstanding operations. Leave it zero when uncertain.

Each source janitor waits 15 seconds plus that bound after it first sees
durable closure. Restart begins a full new wait. At the first due pass
the janitor reads the catalog again and conditionally releases closed
mounts. This costs one GET and one conditional PUT per uncontended batch.
Waiting makes no periodic storage requests.

Scheduled
detector, monitor, policy, data refresh and plugin job loops are disabled
on managed children. No production enablement is implied.

## Authorize a disposable branch

Enable security on the source and every managed gateway. Use a stored
source account with read permission for the concrete index. A static
child administrator cannot stand in for that identity. Run the following
from an operator host with the source catalog configured. The account
rita is an example. Grants do not change the source account.

~~~powershell
oss-node branch access stage logs rita read
oss-node branch access stage logs rita write
oss-node branch access stage logs rita revoke
~~~

Write includes read. Each grant names one permanent branch name, index
and stored user or source API token. Access starts denied. The gateway checks the current
source identity and policy, then matches the concrete index UUID in the
source and child. Single-index and whole-cluster branches use the same
checks. Search and count apply source document and field restrictions.
Filtered identities cannot modify documents or use direct document reads.
An unrestricted source reader with an explicit write grant can edit child
documents. The gateway refuses aliases, wildcard targets, system indices,
bulk requests, management routes and unsupported identity methods.

For a source API token use its public 16-digit hexadecimal ID in the
grant, for example `oss-node branch access stage logs api_token:0123456789abcdef read`.
Tokens require their own grant. Never supply a token secret to this command.

Use the built-in TLS listener for HTTP/1.1 or HTTP/2 with a loopback
HTTP upstream. Cleartext HTTP/2, HTTP/3 and gRPC are refused on managed
branches. Isolate direct HTTP/1.1 on a trusted encrypted network. The unsecured loopback filesystem test fixture has no access
enforcement. Use dedicated service identities and prevent users from
reading the backing store or invoking the operator CLI directly.

A policy change closes admission across all secured branches of this
source. Gateways check before sending results and interrupt blocked
sockets. A client cannot retract bytes already delivered or undo an
acknowledged write. HTTP security updates wait up to ten seconds for
previous operations to finish before applying a change. Retry a failed
update. Grant edits close admission before or alongside publication. A timeout
leaves admission closed until the final acknowledgement. Check the source
and all affected gateways before retrying. A crashed process can strand
an operation or policy fence. Never clear a register on a timeout alone.

A TLS handshake reserves local capacity. Until the first authorized
request, it causes no gateway registration or storage polling. Once
authorized, keepalive holds a ticket and keeps the watcher reading once
per poll period (1 s by default). Close unused clients. The separate limits are 256 TLS
connections and 256 active HTTP operations per gateway, also subject
to listener and worker limits.

The trusted edge address and port bind each request to its TLS output.
The earliest token expiry on a connection closes that connection,
including multiplexed streams. Other TLS connections stay open.
A source policy change still interrupts all registered output.
The gateway closes such a connection as soon as cancellation or the
token's expiry is signalled; it does not poll.

Overlapping requests share registration. An inline grant check adds one
GET per overlap, and overflow grants add one more GET. Identity, index,
policy and output checks cost additional reads: an admission under a new
registration measured 9 store requests on the emulator. The identity and
policy configuration is read again on every admission, because deleting
an API token takes no policy fence. The check that the source index still
exists is reused for one second by requests joining the same registration,
which brings a joining admission to 6. The first inline registration
and final inline release each cost one GET and one conditional PUT without retries.
Transient release errors retry locally with backoff up to five seconds.
A crash loses this queue. Do not rely on retries after a process restart.

Run `oss-node branch access-status` with OSS_BRANCH_CATALOG set to the
source prefix. It reads the marker, root and each registration page. The command
reports open, grant, draining or exclusive, outstanding registrations and
whether grants have overflowed. A registration can cover many requests.
An exclusive owner may be changing source policy. A grant phase indicates an unfinished permission edit.
A persistent count after traffic stops calls for checking gateway health,
store connectivity and retry progress. This command never clears a fence.

### Recover a branch grant through another peer

Inline permission changes commit in one conditional root update. For an
overflow permission the root records the exact grant key digest, prior
generation and new permission while closing admission. If the writer
disappears, the next admission or administrative edit can finish that
change using only the shared store. No receipt or host timeout is needed.
A lost response can mean the change committed. Check the resulting
permission before issuing a different change. An uncontended external
edit without registration pages uses six store requests. Idle deployments
do no background work. Status and output checks never help pending writes.

This recovers a permission change independently of the writer. It leaves
every active output registration and mount intact. A disconnected host
can still be paused between its final permission check and a socket write.
A quorum of peers observing silence cannot prove the socket stopped.
Keep output fenced until acknowledgement or positive exit evidence.
Run the same release on every peer before using the new grant state.

### Recover a stranded gateway registration

Prefer restoring connectivity and allowing automatic release. If a process
has permanently exited, a pending revocation can remain in `draining`.
The following procedure requires deployment administrator access and
independent evidence that every gateway for the source has stopped.

1. Disable gateway restarts and new instances. Stop or externally fence
   every branch gateway for this source. Verify termination through the
   deployment platform. Loss of heartbeat, elapsed time and storage lease
   expiry are insufficient. If any process could still emit output, stop here.
2. Run `oss-node branch access-status` again. For a draining barrier record
   the displayed generation. An exclusive policy writer needs separate
   investigation and cannot be cleared by this procedure.
3. Run `oss-node branch finish-drain GENERATION --all-gateways-fenced`
   with that generation. The flag is an operator attestation. The CLI
   cannot verify external fencing. The operation uses one marker read,
   one access read and one conditional write. It preserves all permissions.
   A changed generation requires a new inspection. Never retry blindly.
4. Check status again. Reapply the intended policy change before allowing
   traffic. A failed source update may have stopped before publication.
   Restore gateway service only after verifying the policy.

### Supervise gateway and policy processes

Use a fresh deployment running the same version everywhere. Set the usual
node environment including OSS_BRANCH_CATALOG and shared S3 storage.
For each gateway and source node run `oss-node branch supervise` as the
foreground parent. For grant changes use
`oss-node branch supervise access dev logs sam revoke` and substitute
the desired branch, index, principal and action. The child inherits the
environment. Reserve OSS_BRANCH_CHILD_INCARNATION for the launcher.
Never copy it between processes or let a descendant serve independently.
Manage the child and parent separately. Stop the child first and allow
the supervisor to finish. The parent returns failure after recovering
a failed child. Use your service manager for restart.

The parent waits on the exact child handle and makes no idle polls.
After exit it advances the root and registration page generations,
removes this child's registrations and mount sessions, and resolves
any exclusive policy change before reopening. Store outages can prolong
recovery. Keep the supervisor alive through retries. A failed policy
request may have committed. Check the resulting policy before retrying.
A multi-step administrative request can complete only a prefix of its
changes. Recovery covers each conditional publication individually.

### Recover a lost supervised source policy writer

A peer can finish an exclusive policy change even if the original host
never returns. Use matching releases everywhere and launch every source
writer under `oss-node branch supervise`. A new admission or policy edit
can interrupt the writer after both the access record and its last
proposal have been quiet for 60 seconds. An absent proposal is eligible.
This can interrupt a slow writer too. Idle deployments do no polling.

To intervene sooner or when object ages are unavailable, run
`oss-node branch access-status` and then
`oss-node branch recover-policy GENERATION` with the observed generation.
Restrict this command to administrators. Inspect status again on conflict
or lost acknowledgement. Another admission can resume `recovering`
immediately. Legacy and unsupervised exclusive owners require separate
investigation.

The peer closes the writer's authority, finishes any recorded conditional
write and seals the proposal slot before reopening. Check the resulting
policy and reapply any unfinished changes. Ambiguous writes may leave
unreferenced data. This procedure never retires gateway registrations.
If status remains `draining`, restore connectivity or use the gateway
recovery procedures with verified termination.

### Recover a rebooted Linux host

Give every host an immutable ID from the deployment platform. Use 1 to 96
lowercase letters, digits or hyphens. The ID must be unique to one machine
for its lifetime and stable across its reboots. Never use a reusable node
name, address, replica number or autoscaling slot. Restrict launcher
arguments to trusted provisioning. Assigning another machine's ID can
incorrectly retire a live gateway.

Run these commands with the usual catalog and storage configuration.
The second example uses a policy command on the same host.

~~~sh
oss-node branch supervise --host worker-0123
oss-node branch supervise --host worker-0123 access dev logs sam revoke
~~~

Use this for every launch that needs host recovery. Arrange for the
supervisor to start after reboot. It reads /proc/sys/kernel/random/boot_id
directly. The kernel identity must stay constant across all processes and
containers on that host and change only after all processes have stopped.
Exclude virtualized per-container boot IDs, cloned running images and
snapshots that can resume an old kernel. If this guarantee is unavailable,
use process supervision without --host.

A different boot finishes the previous boot's cleanup before starting
the child. A same-boot launch leaves other children alone. A lost parent
with an unconfirmed child on the same boot can still strand a drain.
An intervening reboot or verified final host termination can recover it.
No local database or permanently running coordinator is needed. A process
started without --host cannot be linked to the host retroactively.

### Recover permanent host loss in serverless deployments

Connect the infrastructure controller to a durable event consumer for
each affected deployment. The repository provides the recovery command.
Provision the event delivery, identity binding and receipt permissions in
your platform before enabling this path.

1. Record the deployment ID from `oss-node branch access-status` and the
   immutable host ID at provisioning. Retain this pair in the lifecycle event.
2. After the platform confirms irreversible termination of that exact host
   and its output processes, have the trusted controller conditionally create
   an immutable **zero-byte** S3 object at
   `<source-prefix>branch-live-v1-terminated/<deployment-id>/<host-id>`.
   For a source named `main/` the key starts with `main/branch-live-v1-terminated/`.
   Never accept a missed heartbeat, an eviction request or a shutdown in progress.
3. Allow only the trusted termination controller to create receipts. Deny
   writes and deletions by nodes, supervisors, application users and recovery
   workers. Permit the supervisor to check existence, including distinguishing
   absence from an authorization failure. Keep receipts and host registers
   outside lifecycle deletion. Do not reuse catalog prefixes or host IDs.
4. On receipt creation invoke `oss-node branch recover-host worker-0123`
   against the matching catalog. Retry failed deliveries until success
   and alert on persistent failures. Duplicate deliveries are safe.
   When all nodes are offline the platform can launch a short-lived worker
   or deliver the event after startup. The supervisor never polls for loss.

The command refuses missing or malformed evidence. A successful recovery
blocks future launches under that host ID. A permanent network partition
without positive evidence can leave revocation pending indefinitely.

### Registration cost

Inline registrations use 24 bytes plus 33 bytes when supervised and another 32 bytes with host tracking. Grants
start spilling around 4 KiB. When the 64 KiB root fills, registrations
use additional 64 KiB pages. Each paged join checks the root again after
publication. An active paged gateway checks its page as well as the root.
Overlapping checks can share a fresh read. Status, revocation and exit
recovery can touch every page allocated at peak concurrency. A join may
probe full pages before growing the directory. Counts are observational
while the fleet changes. Admission can fail under contention or memory
pressure. The branch catalog, mount sessions and per-node request pools
have separate capacity limits. These operations never enumerate indices.

Host tracking adds one host register GET and one receipt HEAD at same-boot
startup, plus a conditional PUT on first enrollment. A changed boot and a
confirmed termination also scan registration pages and check the bounded
branch catalog. Pending policy recovery can add journal reads and a
conditional write. These costs are independent of index count. The
termination event also costs one external receipt creation. No ordinary
data write or search checks host membership.

## Estimating live catalog requests

Count publication, reads and reclamation separately. On the emulator,
eight successive warm register updates needed eight PUTs. In a small
background pass with no pins, the collector used one control GET, two
conditional control PUTs and seven 32-byte receipt PUTs. A full sweep,
cold links, conflicts or scoped pins cost more. An idle host does not
search for a lost writer's backlog. Restart recovery, explicit GC or
each 128th active collection pass discovers outstanding remote work.
Run manual GC through the last partial page to finish discovery.

A logical child open and mount used two GETs before serving requests.
A source restart still pays for journal discovery. With one unresolved
journal on a truncated page a peer sample can replace further LISTs
with one or two HEADs. A stale sample falls back to discovery.

Source nodes reserve at most 1/64 of the page cache for up to 256
descriptor and manifest entries of at most 4 KiB each. When space is
unavailable the node skips the cache. A repeat hit still requires a
fresh tip check. Measure searches separately from writes and include
background calls in capacity estimates. Run `branch_loopback_latency`
serially to compare searches after refresh and repeated searches on
the same version. These are local emulator measurements.

### Share cancellation reads across busy gateways

Set the cluster setting `serverless.branch.cancellation_peer` to a
trusted wide source node ID. A managed child serves only document routes,
so set it on the source with `PUT /_cluster/settings` before creating the
child; a child reads the register it inherits from its source when it
starts. Leave it empty, the default, for direct checks. The old
`OSS_BRANCH_CHECK_PEER` variable is ignored with a warning. Use matching builds
and the existing signed source transport. Use a small group of gateways
per peer and measure overlap before expanding. Avoid this option if
cross-host calls plus a fresh S3 GET regularly take 25 ms or longer.

The gateway reads the peer lease once at startup. Signing credentials
use the transport cache and its ordinary refresh interval. Only active
inline registrations can use a relay. The peer shares the next root
GET among queued callers. Twelve overlapping polls shared one GET in
the emulator. Serial polls still cost one GET each plus transport.
A timeout can cost both the attempted peer GET and a direct GET.
On peer failure the worker exits and the gateway continues with direct
checks. Restart the gateway to select a replacement. No idle polling
is needed. Paged registrations and final output checks use S3 directly.

### Gateway poll period and capacity

A gateway with requests or TLS connections in flight reads the access
register every `serverless.branch.cancellation_poll_millis` (default
1000) to learn of a revocation, so a busy gateway host issues one GET a
second at the default, 3,600 an hour, or two for a paged registration.
An idle keepalive TLS connection counts as busy; a gateway with nothing
tracked issues none. A finished response is always checked against the
register directly, so the period only bounds how fast running work and
TLS output are interrupted. A longer period cuts
that cost in proportion and lengthens, by the same amount, the time a
revocation takes to interrupt running requests and to let a source
policy fence finish. Set it on the source before creating the child, as
above.

A gateway tracks at most `serverless.branch.gateway_max_operations`
(default 256) requests, and separately as many TLS connections, for
cancellation. Past either bound a new request gets 503 and a new TLS
connection is refused. A TLS connection waiting on its registration
costs no wake-ups: the edge sleeps until the gateway cancels it or its
token deadline passes.

The poll period is capped at 5,000 ms. A source policy change waits at
most 10 s for gateways to release their registrations, and a gateway
releases one only after a poll cancels its work, so a longer period
would make every source security or cluster settings change fail.

The security configuration is read on every admission: deleting an API
token takes no policy fence. Only the check that the child index is the
branch of the current source index is reused, by requests that join the
same registration, for `serverless.branch.index_check_reuse_millis`
(default 1000; 0 checks every request). While it is reused, a source
index deleted and recreated under the same name stays reachable through
the child for up to that long.

### Reduce post-refresh reads

Live sources reuse pack bytes already streamed into a successful
publication or returned by a journal header GET. Each lookup still
checks the current tip. A recent small pack normally needs one HEAD
and no range GET. A cold reader may need both a HEAD and a header GET.
Large packs, concurrent buffer users, cache eviction and remote tip
changes can require additional requests.

The node charges up to another 1/64 of its page cache for at most
64 pack slots of 32 KiB. Each journal may also retain one hot descriptor
record up to 1 KiB, charged on demand. These limits are per node and
journal, independent of the number of indices.

### Storage class and object count

Publication slots are never reused, so the object count of a live source
grows by one for every publication for as long as the source exists. A
superseded record shrinks to a 32-byte receipt but is not deleted. Ten
million publications leave ten million objects of about 320 MB in total.

Keep the source prefix in S3 Standard. Storage classes with a minimum
billable object size, such as Standard-IA, One Zone-IA and Glacier
Instant Retrieval (128 KiB each), would bill those ten million receipts
as about 1.3 TB. Intelligent-Tiering does not move objects under
128 KiB, but charges its per-object monitoring fee only above that size;
it gains nothing here. Exclude the source prefix from lifecycle
transitions as well as from expiry.

### Choose how the source stores receipts

For a new source only, `oss-node branch init-live main/ --logical-retain-small`
keeps superseded manifest, shard head and pack ledger registers whose
entire journal record fits in 4 KiB. The original bytes remain in the
bucket indefinitely, including after index deletion. Use the standard
`--logical` layout if retention policy requires removing that metadata.
This choice persists across restarts and requires compatible nodes.

Each eligible record saves one replacement PUT at the cost of up to
4,064 extra stored bytes compared with a 32-byte receipt. Ten million
such superseded publications can retain up to 40.64 GB extra. This
cost grows with publication history. Data packs, index descriptors
and larger records follow ordinary collection rules. Control updates,
cold discovery and retries are separate costs.

### Stop retaining superseded metadata

With `OSS_BRANCH_CATALOG` set to the live logical source, run
`oss-node branch gc --reclaim-metadata`. This is a one-way change
to ordinary compaction. The command validates the source journals,
disables retention and rewinds collection atomically on the first run.
It processes history up to the observed positions while writes continue.
Schedule the conversion away from branch creation to reduce conflicts.
Retry the same command after a conflict or storage failure. A restart
also resumes ordinary background collection from the saved cursors.

The first conversion can read the entire publication history, including
unrelated indices. Budget for cold link reads and a replacement PUT for
each eligible unpinned record. A whole-cluster or scoped pin can defer
reclamation until retirement. The command keeps the occupied 32-byte
receipt required to reject stale writers. Never delete journal slots
or apply an expiry policy to that prefix.

The background collector and conversion command share a batch of up to
2,048 publications. Each nonempty batch writes one cursor update and
at most one preliminary compaction fence, excluding retries, lifecycle
changes and replacements. The ordinary `branch gc` command keeps its
128-publication limit.

### Versioned S3 journals (experimental)

For a new empty prefix in a general purpose bucket with versioning
enabled, set `OSS_BRANCH_CATALOG=main/` and run
`oss-node branch init-live main/ --versioned`. Use the existing live
branch commands for both index and cluster captures. The filesystem
backend does not implement version history.

Keep bucket versioning enabled continuously. Exclude
`main/live-journal-v3/` from every expiration rule, including noncurrent
expiration. An old version may still hold a current leaf or pinned branch.
Restrict direct writes, unversioned deletes and bucket configuration
changes. In addition to normal store access, the deployment needs
GetBucketVersioning, ListBucketVersions, GetObjectVersion and
DeleteObjectVersion on their applicable resources. Bucket versioning
also retains old versions outside the journal. Account for those
separately, including control records and child data.

A warm uncontended publication takes one conditional PUT. Each changed
leaf can later cost one exact DELETE. Cold paths, retries, pin changes
and cleanup of branch lifetimes incur separate requests. Source open
and each capture sweep list at most 4,096 journal keys and read 17 bytes
from each populated head. A cold historical root can require multiple
history pages. Restart, queue overflow or retirement can scan the
history of affected journals. Manual `oss-node branch gc` does this
synchronously in bounded pages. Retry failed sweeps. A pending
reservation holds back affected deletes until displaced or completed.
Recovery of an expired reservation requires one control CAS, separate
from ordinary version GC.
Use recoverable branch creation for unattended deployments.

The release emulator run covered ordered descriptors, not production
S3 latency, version density limits or multi-host recovery cost. Measure
the target workload before enabling this layout.
