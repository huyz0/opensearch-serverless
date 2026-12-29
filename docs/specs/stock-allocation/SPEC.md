# Stock shard allocation: the routing core

## Serves

The Rust stock cluster manager of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), track A of the leader decision (two design reviews, `/mnt/project-files/stock-mode/m5-leader-options.md` "Decision", Q2 and Q3): the allocation API the leader (track C) calls, landed first so node removal and shard-state actions can be built on it.

## Change

A new crate `oss-stock-allocation` (layer 3, stock family), sans-IO, ported from 3.10.0's `org.opensearch.cluster.routing`:

- `RoutingNodes`: each node's copies, each shard's assigned copies in Java's list order, the unassigned and ignored copies, the inactive and relocating counts and the recovery tallies (incoming and outgoing per node, initial primaries and replicas apart) the throttling decider will read.
- `AllocationService::apply_started_shards`: starting an initializing copy, a relocation target's source removed, a started primary target reinitializing its initializing replicas (a replica relocation started again).
- `AllocationService::apply_failed_shards` with stale shards: stale ids dropped first, failures with `failedShard` infos, a primary failing its initializing replicas first (`PRIMARY_FAILED`), relocations unwound, the active replica on the oldest version promoted (a node gone from the cluster counts as oldest, ties to the first in the list), copies already gone skipped, then the delay markers whose time is up cleared.
- `AllocationService::disassociate_dead_nodes` without the reroute: each node that is no longer a data node, in Java's map order, fails its copies as `NODE_LEFT`, delayed when the index's node-left timeout (else the cluster's, else a minute) is above zero.
- The metadata a round implies: in-sync sets (added on start, removed on stale and completed relocation, forced primaries reset, trimmed to the routed copies then Java's `HashSet` order when they grow past the copies an index can have, a failed primary's id kept while no copy is active), primary terms raised once per shard on a failed active primary or an initialized primary, and each updated index's version raised by one.
- Delayed allocation: a `DelayClock` keeps the monotonic time each unassigned copy became unassigned, returned by every round and given to the next, as Java keeps it on the manager only; `next_delayed_allocation` and `delayed_unassigned_count` for the reroute scheduler.
- `RoutingNodes::initialize_unassigned` and `relocate_shard` for the allocators to come.

The host gives every round its clock (nanos and millis) and new allocation ids; nothing in the crate reads a clock or draws a random number.

Not changed: anything outside the new crate except its workspace member line and its row in the layer table (2 to 3). Not built (later slices): the gateway allocators (primary, replica, batch), the balanced allocator, the deciders (awareness and filter exactly; disk threshold later), reroute and its commands, auto-expand replicas, the restore updater.

Known limits: a round while the cluster migrates to a remote store, or with a restore in progress, is refused; shard splits are not modelled; Java shuffles unassigned copies each round, here they keep their order (only two unassigned copies of one shard could differ); in-sync sets of indices a round does not touch keep their received order, where a Java manager would have re-sized them on read; Java's HashMap turning a crowded bucket into a tree is not modelled; the whole state is cloned for the next one until the cluster-state crate shares indices.

## Acceptance criteria

- AC-1: for every case Java 3.10.0's `AllocationService` recorded with allocators that place nothing (`crates/stock-allocation/tests/fixtures/allocation.txt`, 42 cases: started primaries, replicas, relocation targets with replicas reinitialized and replica relocations restarted, in-sync trims by routing and by hash order; failed primaries with promotion, with initializing or relocating replicas, stale or kept, two failures in one batch, lone and initializing primaries, initializing replicas, relocation sources and targets of primaries and replicas, unknown copies, stale ids alone and with failures, delay markers cleared and kept; dead nodes with promotion and delay, index and cluster timeouts, two nodes, relocation sources and targets, initializing primaries, no node and every node; table order by node id hash, after a relocated primary starts and after a dead node in a thirteen-node map, an in-sync trim to twelve, indices sharing a bucket listed as their copies are met), the next state equals Java's, with each shard's copies and each in-sync set in Java's wire order, up to the allocation ids a round draws and wall times inside the recorded window; every case but two (an unknown copy, no dead node) changes the state.
- AC-2: a node-left delay runs on the clock the rounds pass on: half a timeout later half is left, a reader without the clock starts the full delay again, a failed-shard round past the timeout clears every marker and none is left to schedule; node settings sit under the cluster's persistent and transient settings.
- AC-3: refused with an error, never a panic: starting a copy that is not initializing or not there, a failed or stale copy or a delayed copy of an unknown index (name and uuid), a round while migrating to a remote store, a node-left timeout that does not parse or is negative, two copies of a shard on one node, a peer recovery with no primary, an index without its replica count; time values parse and are refused with Java's words.
- AC-4: the recovery tallies recounted from the copies equal the kept ones after every recorded round and after initialize, start, relocate and start of a target.
- AC-5: `String.hashCode` and Java `HashSet` iteration order (buckets, insertion order within one, growth past three quarters after `put`, before `computeIfAbsent`; a copied set sized as JDK 19 and later size it) match Java's.
- AC-6: the crate depends only on lower stock and core crates (`scripts/check-layering.py`), and its line coverage is at least 95%.
