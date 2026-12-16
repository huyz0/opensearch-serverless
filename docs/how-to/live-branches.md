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

## Security on a branch

A branch starts with its source's security as it was at the fork: stored
users, roles, role mappings, tenants, action groups and the rest of the
security configuration ride the same cut as the data. After the fork the
branch's security is its own ([ADR 0216](../adr/0216-detached-branch-security.md)).

- A change on the source, a revoke included, does not reach existing
  branches. A user who could read an index at the fork can still read the
  branch's copy of it, as of the fork. Revoke them on the branch with the
  ordinary security API, or retire the branch.
- A change on the branch stays on the branch.
- Credentials do not cross. An API token or on-behalf-of token works only
  on the deployment that issued it: source tokens admit no one on a
  branch, and branch tokens admit no one on the source. Issue new tokens
  on the branch.
- Whoever can write the source's storage prefix can fork it. Treat that
  write access as the authority to copy the source and its security. A
  branch administrator can loosen document and field rules on the data
  copied at the fork and so expose what the source hid: granting fork
  rights grants that.
- A managed branch without security serves only a local test, a
  filesystem store on a loopback address.
- The source pays nothing for its branches: no store request, no wait on
  a security or `_cluster/settings` change, and no state per branch.

Start a branch node with the same static administrator settings as the
source, or with its own; the static administrator is node configuration,
not part of the cut.

### Upgrade a source created before this

A source provisioned by an earlier build keeps its security outside the
journal, and a fork of it is refused until it is copied in. Retire every
existing branch of it first: a branch forked before the copy has no
security in its cut, so it is refused at mount, and the copy is refused
while any branch holds a pin. Then run this once, with the source catalog
and store configured, and restart the source's nodes:

```powershell
oss-node branch journal-security
```

It lists the source's `security/` prefix (twice when nothing writes), copies each object, and
leaves a fence value in place of each copied register, so a node still
using the old copy fails its next security change rather than losing it.
Until they restart, the source's nodes read the fence and answer secured
requests as unavailable once their last good read ages out, and an
interrupted copy leaves fenced sets unreadable until it is rerun. After
restarting the source's nodes, run the command once more: it copies any
set a node created on the old layout meanwhile. It is safe to rerun after
an interruption. There is no rollback to an
earlier build afterwards: it cannot open the source. A new source journals
security from the start and needs no step.

Sealed-prefix branches gain their base's security the same way when
started by this build. A sealed branch that never changed its own users
or role mappings then admits the base's users under the base's mappings:
check each such branch's security before starting it on this build.

A source whose access register still holds registrations or a policy
fence from a build that ran branch gateways refuses to open. Retire those
branches with the previous build first; its `oss-node branch
access-status` shows what remains. Grants left in the register are inert.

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
