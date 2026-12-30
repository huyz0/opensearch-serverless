package org.opensearch.cluster.routing;

import java.io.PrintWriter;
import java.lang.reflect.Constructor;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

import org.opensearch.Version;
import org.opensearch.cluster.ClusterModule;
import org.opensearch.cluster.ClusterName;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.EmptyClusterInfoService;
import org.opensearch.cluster.metadata.IndexMetadata;
import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.node.DiscoveryNodeRole;
import org.opensearch.cluster.node.DiscoveryNodes;
import org.opensearch.cluster.routing.allocation.AllocateUnassignedDecision;
import org.opensearch.cluster.routing.allocation.AllocationService;
import org.opensearch.cluster.routing.allocation.ExistingShardsAllocator;
import org.opensearch.cluster.routing.allocation.FailedShard;
import org.opensearch.cluster.routing.allocation.MoveDecision;
import org.opensearch.cluster.routing.allocation.RoutingAllocation;
import org.opensearch.cluster.routing.allocation.ShardAllocationDecision;
import org.opensearch.cluster.routing.allocation.StaleShard;
import org.opensearch.cluster.routing.allocation.allocator.ShardsAllocator;
import org.opensearch.cluster.routing.allocation.decider.AllocationDeciders;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.Settings;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.NamedWriteableAwareStreamInput;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.snapshots.SnapshotShardSizeInfo;

/**
 * Records what OpenSearch 3.10.0's own AllocationService makes of given
 * cluster states: applyStartedShards, applyFailedShards (with stale
 * shards) and disassociateDeadNodes without reroute. The allocators do
 * nothing, so each case shows the routing core alone. A case is a block of
 * lines: its name, the operation, its arguments, the state before and after
 * in hex (3.10.0 wire), and the wall clock in millis around the call.
 * Every state before is read back from its bytes first, as a node that
 * received it would hold it.
 */
public final class AllocationRecordings {
    static final NamedWriteableRegistry REGISTRY = new NamedWriteableRegistry(ClusterModule.getNamedWriteables());
    static final String[] NODES = { "n1", "n2", "n3", "n4" };

    static final class NoopGateway implements ExistingShardsAllocator {
        public void beforeAllocation(RoutingAllocation allocation) {}
        public void afterPrimariesBeforeReplicas(RoutingAllocation allocation) {}
        public void allocateUnassigned(ShardRouting s, RoutingAllocation a, UnassignedAllocationHandler h) {}
        public AllocateUnassignedDecision explainUnassignedShardAllocation(ShardRouting s, RoutingAllocation a) {
            return AllocateUnassignedDecision.NOT_TAKEN;
        }
        public void cleanCaches() {}
        public void applyStartedShards(List<ShardRouting> s, RoutingAllocation a) {}
        public void applyFailedShards(List<FailedShard> s, RoutingAllocation a) {}
        public int getNumberOfInFlightFetches() { return 0; }
    }

    static final class NoopShards implements ShardsAllocator {
        public void allocate(RoutingAllocation allocation) {}
        public ShardAllocationDecision decideShardAllocation(ShardRouting shard, RoutingAllocation allocation) {
            return new ShardAllocationDecision(AllocateUnassignedDecision.NOT_TAKEN, MoveDecision.NOT_TAKEN);
        }
    }

    static AllocationService service() {
        AllocationService s = new AllocationService(
            new AllocationDeciders(Collections.emptyList()),
            new NoopShards(),
            EmptyClusterInfoService.INSTANCE,
            () -> SnapshotShardSizeInfo.EMPTY,
            new org.opensearch.cluster.ClusterManagerMetrics(org.opensearch.telemetry.metrics.noop.NoopMetricsRegistry.INSTANCE)
        );
        s.setExistingShardsAllocators(Collections.singletonMap("gateway_allocator", new NoopGateway()));
        return s;
    }

    static AllocationId aid(String id, String relocationId) throws Exception {
        Constructor<AllocationId> c = AllocationId.class.getDeclaredConstructor(String.class, String.class, List.class, String.class);
        c.setAccessible(true);
        return c.newInstance(id, relocationId, null, null);
    }

    /** A copy: state U, I, S or R; for R, relocating to `to` with target id `rid`. */
    static ShardRouting copy(Index index, int shard, String node, boolean primary, char state, String id, String to, String rid,
        boolean existing) throws Exception {
        ShardId sid = new ShardId(index, shard);
        switch (state) {
            case 'U': {
                RecoverySource rs = primary ? (existing ? RecoverySource.ExistingStoreRecoverySource.INSTANCE
                    : RecoverySource.EmptyStoreRecoverySource.INSTANCE) : RecoverySource.PeerRecoverySource.INSTANCE;
                UnassignedInfo ui = existing ? new UnassignedInfo(UnassignedInfo.Reason.CLUSTER_RECOVERED, null)
                    : new UnassignedInfo(UnassignedInfo.Reason.INDEX_CREATED, null);
                return new ShardRouting(sid, null, null, primary, false, ShardRoutingState.UNASSIGNED, rs, ui, null, -1);
            }
            case 'I': {
                RecoverySource rs = primary ? (existing ? RecoverySource.ExistingStoreRecoverySource.INSTANCE
                    : RecoverySource.EmptyStoreRecoverySource.INSTANCE) : RecoverySource.PeerRecoverySource.INSTANCE;
                UnassignedInfo ui = new UnassignedInfo(existing ? UnassignedInfo.Reason.CLUSTER_RECOVERED
                    : UnassignedInfo.Reason.INDEX_CREATED, null);
                return new ShardRouting(sid, node, null, primary, false, ShardRoutingState.INITIALIZING, rs, ui, aid(id, null), 100);
            }
            case 'S':
                return new ShardRouting(sid, node, null, primary, false, ShardRoutingState.STARTED, null, null, aid(id, null), -1);
            case 'R':
                return new ShardRouting(sid, node, to, primary, false, ShardRoutingState.RELOCATING, null, null, aid(id, rid), 200);
            default:
                throw new IllegalArgumentException("state " + state);
        }
    }

    /** One index: name, shards and replicas, its copies, in-sync ids and terms per shard, extra settings. */
    static final class Idx {
        final Index index;
        final int shards, replicas;
        final List<ShardRouting> copies = new ArrayList<>();
        final Map<Integer, Set<String>> inSync = new LinkedHashMap<>();
        final Map<Integer, Long> terms = new LinkedHashMap<>();
        final Settings.Builder extra = Settings.builder();

        Idx(String name, int shards, int replicas) {
            this.index = new Index(name, name + "-uuid");
            this.shards = shards;
            this.replicas = replicas;
        }

        Idx c(int shard, String node, boolean primary, char state, String id) throws Exception {
            copies.add(copy(index, shard, node, primary, state, id, null, null, false));
            return this;
        }

        Idx cx(int shard, String node, boolean primary, char state, String id) throws Exception {
            copies.add(copy(index, shard, node, primary, state, id, null, null, true));
            return this;
        }

        Idx r(int shard, String node, boolean primary, String id, String to, String rid) throws Exception {
            copies.add(copy(index, shard, node, primary, 'R', id, to, rid, false));
            return this;
        }

        Idx sync(int shard, String... ids) {
            inSync.put(shard, new HashSet<>(Arrays.asList(ids)));
            return this;
        }

        Idx term(int shard, long t) {
            terms.put(shard, t);
            return this;
        }

        Idx set(String k, String v) {
            extra.put(k, v);
            return this;
        }
    }

    static ClusterState state(Settings cluster, String[] nodes, Idx... indices) throws Exception {
        Metadata.Builder md = Metadata.builder().persistentSettings(cluster);
        RoutingTable.Builder rt = RoutingTable.builder();
        for (Idx i : indices) {
            Settings s = Settings.builder()
                .put(IndexMetadata.SETTING_VERSION_CREATED, Version.V_3_10_0)
                .put(IndexMetadata.SETTING_INDEX_UUID, i.index.getUUID())
                .put(IndexMetadata.SETTING_NUMBER_OF_SHARDS, i.shards)
                .put(IndexMetadata.SETTING_NUMBER_OF_REPLICAS, i.replicas)
                .put(i.extra.build())
                .build();
            IndexMetadata.Builder im = IndexMetadata.builder(i.index.getName()).settings(s).version(7);
            for (Map.Entry<Integer, Set<String>> e : i.inSync.entrySet()) im.putInSyncAllocationIds(e.getKey(), e.getValue());
            for (Map.Entry<Integer, Long> e : i.terms.entrySet()) im.primaryTerm(e.getKey(), e.getValue());
            md.put(im.build(), false);
            IndexRoutingTable.Builder irt = IndexRoutingTable.builder(i.index);
            for (int shard = 0; shard < i.shards; shard++) {
                IndexShardRoutingTable.Builder b = new IndexShardRoutingTable.Builder(new ShardId(i.index, shard));
                for (ShardRouting c : i.copies) if (c.id() == shard) b.addShard(c);
                irt.addIndexShard(b.build());
            }
            rt.add(irt.build());
        }
        DiscoveryNodes.Builder dn = DiscoveryNodes.builder();
        dn.add(node("m1", 1, true));
        for (int n = 0; n < nodes.length; n++) dn.add(node(nodes[n], 10 + n, false));
        dn.clusterManagerNodeId("m1").localNodeId("m1");
        ClusterState built = ClusterState.builder(new ClusterName("rig")).version(42).stateUUID("before-uuid")
            .metadata(md).routingTable(rt.build()).nodes(dn).build();
        return readBack(bytes(built));
    }

    static DiscoveryNode node(String id, int last, boolean manager) throws Exception {
        TransportAddress address = new TransportAddress(InetAddress.getByAddress(new byte[] { 10, 0, 0, (byte) last }), 9300);
        Set<DiscoveryNodeRole> roles = manager
            ? new HashSet<>(Arrays.asList(DiscoveryNodeRole.CLUSTER_MANAGER_ROLE))
            : new HashSet<>(Arrays.asList(DiscoveryNodeRole.DATA_ROLE));
        return new DiscoveryNode(id, id, id + "-eph", "host-" + id, "10.0.0." + last, address, Collections.emptyMap(), roles,
            Version.V_3_10_0);
    }

    static ClusterState without(ClusterState s, String... gone) {
        DiscoveryNodes.Builder b = DiscoveryNodes.builder(s.nodes());
        for (String g : gone) b.remove(g);
        return ClusterState.builder(s).nodes(b).build();
    }

    static byte[] bytes(ClusterState s) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(Version.V_3_10_0);
        s.writeTo(out);
        return BytesReference.toBytes(out.bytes());
    }

    static ClusterState readBack(byte[] b) throws Exception {
        StreamInput in = new NamedWriteableAwareStreamInput(
            BytesReference.fromByteBuffer(java.nio.ByteBuffer.wrap(b)).streamInput(), REGISTRY);
        in.setVersion(Version.V_3_10_0);
        ClusterState s = ClusterState.readFrom(in, null);
        if (in.available() != 0) throw new IllegalStateException("bytes left reading back");
        return s;
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    static ShardRouting find(ClusterState s, String index, int shard, String id) {
        for (ShardRouting r : s.routingTable().index(index).shard(shard).shards()) {
            if (r.allocationId() != null && r.allocationId().getId().equals(id)) return r;
            if (r.relocating() && r.getTargetRelocatingShard().allocationId().getId().equals(id)) return r.getTargetRelocatingShard();
        }
        throw new IllegalStateException("no copy " + index + "/" + shard + "/" + id);
    }

    final PrintWriter out;
    final AllocationService service = service();

    AllocationRecordings(PrintWriter out) {
        this.out = out;
    }

    void started(String name, ClusterState before, String... refs) throws Exception {
        List<ShardRouting> shards = new ArrayList<>();
        List<String> args = new ArrayList<>();
        for (String ref : refs) {
            String[] p = ref.split("/");
            shards.add(find(before, p[0], Integer.parseInt(p[1]), p[2]));
            args.add("started " + p[0] + " " + p[1] + " " + p[2]);
        }
        long t0 = System.currentTimeMillis();
        ClusterState after = service.applyStartedShards(before, shards);
        long t1 = System.currentTimeMillis();
        emit(name, "started", args, before, after, t0, t1);
    }

    /** refs: "index/shard/id/stale/message" for failures, "!index/shard/id" for stale shards. */
    void failed(String name, ClusterState before, String... refs) throws Exception {
        List<FailedShard> failed = new ArrayList<>();
        List<StaleShard> stale = new ArrayList<>();
        List<String> args = new ArrayList<>();
        for (String ref : refs) {
            if (ref.startsWith("!")) {
                String[] p = ref.substring(1).split("/");
                stale.add(new StaleShard(new ShardId(before.metadata().index(p[0]).getIndex(), Integer.parseInt(p[1])), p[2]));
                args.add("stale " + p[0] + " " + p[1] + " " + p[2]);
                continue;
            }
            String[] p = ref.split("/", 5);
            ShardRouting r;
            try {
                r = find(before, p[0], Integer.parseInt(p[1]), p[2]);
            } catch (IllegalStateException gone) {
                // A copy no longer in the table: Java skips it.
                r = TestCopy.ghost(before.metadata().index(p[0]).getIndex(), Integer.parseInt(p[1]), p[2]);
            }
            failed.add(new FailedShard(r, p[4], null, p[3].equals("1")));
            args.add("failed " + p[0] + " " + p[1] + " " + p[2] + " " + p[3] + " " + p[4]);
        }
        long t0 = System.currentTimeMillis();
        ClusterState after = service.applyFailedShards(before, failed, stale);
        long t1 = System.currentTimeMillis();
        emit(name, "failed", args, before, after, t0, t1);
    }

    void dead(String name, ClusterState before) throws Exception {
        long t0 = System.currentTimeMillis();
        ClusterState after = service.disassociateDeadNodes(before, false, "test");
        long t1 = System.currentTimeMillis();
        emit(name, "dead", Collections.emptyList(), before, after, t0, t1);
    }

    static final class TestCopy {
        static ShardRouting ghost(Index index, int shard, String id) throws Exception {
            return new ShardRouting(new ShardId(index, shard), "n4", null, false, false, ShardRoutingState.STARTED, null, null,
                aid(id, null), -1);
        }
    }

    void emit(String name, String op, List<String> args, ClusterState before, ClusterState after, long t0, long t1) throws Exception {
        // The state after keeps the version; give it its own uuid so a reader can tell them apart.
        out.println("case " + name);
        out.println("op " + op);
        for (String a : args) out.println("arg " + a);
        out.println("before " + hex(bytes(before)));
        out.println("after " + hex(bytes(after)));
        out.println("millis " + t0 + " " + t1);
        out.println("end");
    }

    void record() throws Exception {
        Settings none = Settings.EMPTY;
        String[] n3 = { "n1", "n2", "n3" };
        String[] n4 = NODES;

        // applyStartedShards
        started("start_new_primary", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'I', "p0").c(0, null, false, 'U', null)), "i/0/p0");
        started("start_replica", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'I', "r0").sync(0, "p0").term(0, 1)), "i/0/r0");
        started("start_existing_primary_kept_in_sync", state(none, n3,
            new Idx("i", 1, 1).cx(0, "n1", true, 'I', "p0").c(0, null, false, 'U', null).sync(0, "p0").term(0, 3)), "i/0/p0");
        started("start_two_shards", state(none, n3,
            new Idx("i", 2, 1).c(0, "n1", true, 'I', "p0").c(0, null, false, 'U', null)
                .c(1, "n2", true, 'S', "p1").c(1, "n3", false, 'I', "r1").sync(1, "p1").term(1, 1)), "i/0/p0", "i/1/r1");
        started("start_relocated_primary", state(none, n4,
            new Idx("i", 1, 1).r(0, "n1", true, "p0", "n3", "x0").c(0, "n2", false, 'I', "r0").sync(0, "p0").term(0, 2)),
            "i/0/x0");
        started("start_relocated_primary_moves_replica_relocation", state(none, n4,
            new Idx("i", 1, 2).r(0, "n1", true, "p0", "n3", "x0").r(0, "n2", false, "r0", "n4", "y0").c(0, null, false, 'U', null)
                .sync(0, "p0", "r0").term(0, 2)), "i/0/x0");
        started("start_relocated_replica", state(none, n4,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").r(0, "n2", false, "r0", "n4", "y0").sync(0, "p0", "r0").term(0, 1)),
            "i/0/y0");
        started("start_trims_in_sync_to_assigned", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'I', "r0").sync(0, "p0", "ghost1").term(0, 1)),
            "i/0/r0");
        started("start_trims_in_sync_by_hash_order", state(none, n4,
            new Idx("i", 1, 2).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'I', "r0").c(0, null, false, 'U', null)
                .sync(0, "p0", "AAAAAAAAAAAAAAAAAAAAAA", "zzzzzzzzzzzzzzzzzzzzzz", "Mq2xG0kWQ3KpR1d9TfYbVA").term(0, 1)),
            "i/0/r0");

        // applyFailedShards
        ClusterState three = state(none, n3,
            new Idx("i", 1, 2).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").c(0, "n3", false, 'S', "r1")
                .sync(0, "p0", "r0", "r1").term(0, 4));
        failed("fail_primary_promotes_replica", three, "i/0/p0/0/boom");
        failed("fail_primary_stale", three, "i/0/p0/1/gone for good");
        failed("fail_primary_and_promoted_replica", three, "i/0/p0/0/first", "i/0/r0/0/second");
        failed("fail_replica_stale", three, "i/0/r1/1/stale copy");
        failed("fail_replica_kept_in_sync", three, "i/0/r1/0/transient");
        failed("fail_primary_with_initializing_replica", state(none, n3,
            new Idx("i", 1, 2).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").c(0, "n3", false, 'I', "r1")
                .sync(0, "p0", "r0").term(0, 1)), "i/0/p0/0/primary died");
        failed("fail_lone_primary", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, null, false, 'U', null).sync(0, "p0").term(0, 1)),
            "i/0/p0/0/disk broke");
        failed("fail_initializing_primary", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'I', "p0").c(0, null, false, 'U', null)), "i/0/p0/0/could not start");
        failed("fail_initializing_replica", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'I', "r0").sync(0, "p0").term(0, 1)),
            "i/0/r0/0/recovery failed");
        ClusterState relocating = state(none, n4,
            new Idx("i", 1, 1).r(0, "n1", true, "p0", "n3", "x0").c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 2));
        failed("fail_relocating_primary_source", relocating, "i/0/p0/0/source died");
        failed("fail_relocation_target", relocating, "i/0/x0/0/target died");
        ClusterState replicaMoving = state(none, n4,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").r(0, "n2", false, "r0", "n4", "y0").sync(0, "p0", "r0").term(0, 1));
        failed("fail_relocating_replica_source", replicaMoving, "i/0/r0/0/source died");
        failed("fail_primary_while_replica_relocates", replicaMoving, "i/0/p0/0/primary died");
        failed("fail_unknown_copy", three, "i/0/nobody/0/not here");
        failed("stale_ids_only", state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, null, false, 'U', null).sync(0, "p0", "old").term(0, 1)),
            "!i/0/old");
        failed("stale_and_failed", state(none, n3,
            new Idx("i", 1, 2).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").c(0, null, false, 'U', null)
                .sync(0, "p0", "r0", "old").term(0, 1)), "!i/0/old", "i/0/r0/1/stale too");
        ClusterState delayed = state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1)
                .set("index.unassigned.node_left.delayed_timeout", "0s"),
            new Idx("j", 1, 1).c(0, "n1", true, 'S', "q0").c(0, "n3", false, 'S', "s0").sync(0, "q0", "s0").term(0, 1));
        ClusterState lostReplica = service.disassociateDeadNodes(without(delayed, "n2"), false, "test");
        ClusterState markedDelayed = readBack(bytes(markDelayed(lostReplica)));
        failed("delay_marker_removed_when_timeout_passed", markedDelayed, "j/0/s0/0/other index");
        ClusterState keep = state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1),
            new Idx("j", 1, 1).c(0, "n1", true, 'S', "q0").c(0, "n3", false, 'S', "s0").sync(0, "q0", "s0").term(0, 1));
        ClusterState keptDelayed = readBack(bytes(service.disassociateDeadNodes(without(keep, "n2"), false, "test")));
        failed("delay_marker_kept_before_timeout", keptDelayed, "j/0/s0/0/other index");

        // disassociateDeadNodes
        ClusterState two = state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1),
            new Idx("j", 1, 1).c(0, "n2", true, 'S', "q0").c(0, "n1", false, 'S', "s0").sync(0, "q0", "s0").term(0, 5));
        dead("dead_node_promotes_and_delays", without(two, "n1"));
        dead("dead_node_index_timeout_zero", without(state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1)
                .set("index.unassigned.node_left.delayed_timeout", "0")), "n2"));
        dead("dead_node_cluster_timeout", without(state(
            Settings.builder().put("cluster.routing.allocation.unassigned.node_left.delayed_timeout", "0s").build(), n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1),
            new Idx("j", 1, 1).c(0, "n1", true, 'S', "q0").c(0, "n2", false, 'S', "s0").sync(0, "q0", "s0").term(0, 1)
                .set("index.unassigned.node_left.delayed_timeout", "5m")), "n2"));
        dead("dead_two_nodes", without(three, "n1", "n2"));
        dead("dead_relocation_source", without(relocating, "n1"));
        dead("dead_relocation_target", without(relocating, "n3"));
        dead("dead_replica_relocation_target", without(replicaMoving, "n4"));
        dead("dead_initializing_primary", without(state(none, n3,
            new Idx("i", 1, 1).c(0, "n1", true, 'I', "p0").c(0, null, false, 'U', null)), "n1"));
        dead("dead_none", three);
        dead("dead_all_copies", without(three, "n1", "n2", "n3"));

        // Table order: Java rebuilds each shard's list node by node in its
        // HashMap's order of node ids, a node's primaries before replicas.
        started("order_nodes_by_id_hash", state(none, new String[] { "nb", "na" },
            new Idx("i", 1, 1).c(0, "nb", true, 'S', "p0").c(0, "na", false, 'I', "r0").sync(0, "p0").term(0, 1)), "i/0/r0");
        started("order_relocated_primary_after_replica_node", state(none, n3,
            new Idx("i", 1, 1).r(0, "n1", true, "p0", "n2", "x0").c(0, "n3", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1)),
            "i/0/x0");
        String[] thirteen = { "sa", "sb", "sc", "sd", "se", "sf", "sg", "sh", "si", "sj", "sk", "sl", "sm" };
        Idx wide = new Idx("i", 1, 12);
        List<String> wideIds = new ArrayList<>();
        for (int n = thirteen.length - 1; n >= 0; n--) {
            boolean primary = thirteen[n].equals("sg");
            String id = primary ? "p0" : "r" + n;
            wide.c(0, thirteen[n], primary, 'S', id);
            wideIds.add(id);
        }
        wide.sync(0, wideIds.toArray(new String[0])).term(0, 1);
        dead("order_after_dead_node_keeps_map_size", without(state(none, thirteen, wide), "sa"));
        Idx trim = new Idx("i", 1, 11).c(0, "sa", true, 'S', "p0");
        List<String> trimIds = new ArrayList<>(List.of("p0", "gone"));
        for (int n = 1; n <= 11; n++) {
            trim.c(0, thirteen[n], false, n == 11 ? 'I' : 'S', "r" + n);
            if (n < 11) trimIds.add("r" + n);
        }
        trim.sync(0, trimIds.toArray(new String[0])).term(0, 1);
        started("trim_in_sync_to_twelve", state(none, thirteen, trim), "i/0/r11");
        // "a" and "q" share a bucket: the new table lists them as its copies
        // are first met, node by node, not as the old table did.
        started("order_indices_as_copies_are_met", state(none, n3,
            new Idx("a", 1, 0).c(0, "n2", true, 'S', "a0").sync(0, "a0").term(0, 1),
            new Idx("q", 1, 1).c(0, "n1", true, 'S', "q0").c(0, "n2", false, 'I', "q1").sync(0, "q0").term(0, 1)), "q/0/q1");
    }

    /** The replica the node left with, marked delayed though its index's timeout is 0. */
    static ClusterState markDelayed(ClusterState s) {
        RoutingTable.Builder rt = RoutingTable.builder(s.routingTable());
        IndexRoutingTable i = s.routingTable().index("i");
        IndexRoutingTable.Builder irt = IndexRoutingTable.builder(i.getIndex());
        IndexShardRoutingTable.Builder b = new IndexShardRoutingTable.Builder(new ShardId(i.getIndex(), 0));
        for (ShardRouting r : i.shard(0).shards()) {
            if (r.unassigned()) {
                UnassignedInfo u = r.unassignedInfo();
                UnassignedInfo marked = new UnassignedInfo(u.getReason(), u.getMessage(), null, 0, u.getUnassignedTimeInNanos(),
                    u.getUnassignedTimeInMillis(), true, u.getLastAllocationStatus(), u.getFailedNodeIds());
                r = new ShardRouting(r.shardId(), null, null, r.primary(), false, ShardRoutingState.UNASSIGNED, r.recoverySource(),
                    marked, null, -1);
            }
            b.addShard(r);
        }
        irt.addIndexShard(b.build());
        rt.add(irt);
        return ClusterState.builder(s).routingTable(rt.build()).build();
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("allocation.txt"), StandardCharsets.UTF_8))) {
            new AllocationRecordings(out).record();
        }
    }
}
