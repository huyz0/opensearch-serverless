package org.opensearch.cluster.routing;

import java.io.PrintWriter;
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
import java.util.TreeMap;
import org.opensearch.Version;
import org.opensearch.cluster.ClusterName;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.ClusterInfo;
import org.opensearch.cluster.metadata.IndexMetadata;
import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.node.DiscoveryNodeRole;
import org.opensearch.cluster.node.DiscoveryNodes;
import org.opensearch.cluster.routing.allocation.RoutingAllocation;
import org.opensearch.cluster.routing.allocation.decider.AllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.AllocationDeciders;
import org.opensearch.cluster.routing.allocation.decider.AwarenessAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.Decision;
import org.opensearch.cluster.routing.allocation.decider.FilterAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.MaxRetryAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ReplicaAfterPrimaryActiveAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.SameShardAllocationDecider;
import org.opensearch.common.settings.ClusterSettings;
import org.opensearch.common.settings.Settings;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.snapshots.SnapshotShardSizeInfo;

/**
 * What 3.10.0's allocation deciders (max_retry, replica_after_primary_active,
 * filter, same_shard, awareness, in ClusterModule's order) answer for every
 * copy of a recorded state on every data node, debugging on (each decider's
 * label, type and explanation) and off (the type alone). Writes deciders.txt.
 */
public final class DeciderRecordings {
    final PrintWriter out;

    DeciderRecordings(PrintWriter out) {
        this.out = out;
    }

    /** A data node: id, last IP byte, host name, host address, attributes as k=v. */
    static DiscoveryNode data(String id, int last, String hostName, String hostAddress, String... attrs) throws Exception {
        TransportAddress address = new TransportAddress(InetAddress.getByAddress(new byte[] { 10, 0, 0, (byte) last }), 9300);
        Map<String, String> a = new TreeMap<>();
        for (String kv : attrs) {
            String[] p = kv.split("=", 2);
            a.put(p[0], p[1]);
        }
        return new DiscoveryNode(id, id, id + "-eph", hostName, hostAddress, address, a,
            new HashSet<>(Arrays.asList(DiscoveryNodeRole.DATA_ROLE)), Version.V_3_10_0);
    }

    static ShardRouting failedCopy(AllocationRecordings.Idx i, int shard, boolean primary, int failures) {
        UnassignedInfo ui = new UnassignedInfo(UnassignedInfo.Reason.ALLOCATION_FAILED, "failed to start", null, failures,
            0, 1_700_000_000_000L, false, UnassignedInfo.AllocationStatus.NO_ATTEMPT, Set.of());
        RecoverySource rs = primary ? RecoverySource.ExistingStoreRecoverySource.INSTANCE : RecoverySource.PeerRecoverySource.INSTANCE;
        return new ShardRouting(new ShardId(i.index, shard), null, null, primary, false, ShardRoutingState.UNASSIGNED, rs, ui, null, -1);
    }

    static ShardRouting shrunkCopy(AllocationRecordings.Idx i, int shard) {
        UnassignedInfo ui = new UnassignedInfo(UnassignedInfo.Reason.INDEX_CREATED, null, null, 0,
            0, 1_700_000_000_000L, false, UnassignedInfo.AllocationStatus.NO_ATTEMPT, Set.of());
        return new ShardRouting(new ShardId(i.index, shard), null, null, true, false, ShardRoutingState.UNASSIGNED,
            RecoverySource.LocalShardsRecoverySource.INSTANCE, ui, null, -1);
    }

    static ClusterState state(Settings cluster, List<DiscoveryNode> nodes, AllocationRecordings.Idx... indices) throws Exception {
        Metadata.Builder md = Metadata.builder().persistentSettings(cluster);
        RoutingTable.Builder rt = RoutingTable.builder();
        for (AllocationRecordings.Idx i : indices) {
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
        dn.add(AllocationRecordings.node("m1", 1, true));
        for (DiscoveryNode n : nodes) dn.add(n);
        dn.clusterManagerNodeId("m1").localNodeId("m1");
        ClusterState built = ClusterState.builder(new ClusterName("rig")).version(42).stateUUID("before-uuid")
            .metadata(md).routingTable(rt.build()).nodes(dn).build();
        return AllocationRecordings.readBack(AllocationRecordings.bytes(built));
    }

    static String type(Decision d) {
        return d.type().name();
    }

    void write(String op, ShardRouting copy, int pos, String node, Decision off, Decision on) {
        out.println("a " + op + " " + copy.getIndexName() + " " + copy.id() + " " + pos + " " + node + " " + type(off) + " " + type(on));
        List<Decision> parts = on instanceof Decision.Multi ? ((Decision.Multi) on).getDecisions() : List.of(on);
        for (Decision d : parts) {
            String label = d.label() == null ? "-" : d.label();
            String explanation = d.getExplanation() == null ? "" : d.getExplanation();
            if (explanation.contains("\n")) throw new IllegalStateException("newline in " + explanation);
            out.println("d " + label + " " + type(d) + " " + explanation);
        }
    }

    void record(String name, ClusterState state) throws Exception {
        Settings merged = state.metadata().settings();
        ClusterSettings cs = new ClusterSettings(merged, Set.of(
            FilterAllocationDecider.CLUSTER_ROUTING_REQUIRE_GROUP_SETTING,
            FilterAllocationDecider.CLUSTER_ROUTING_INCLUDE_GROUP_SETTING,
            FilterAllocationDecider.CLUSTER_ROUTING_EXCLUDE_GROUP_SETTING,
            org.opensearch.node.remotestore.RemoteStoreNodeService.MIGRATION_DIRECTION_SETTING,
            org.opensearch.node.remotestore.RemoteStoreNodeService.REMOTE_STORE_COMPATIBILITY_MODE_SETTING,
            SameShardAllocationDecider.CLUSTER_ROUTING_ALLOCATION_SAME_HOST_SETTING,
            AwarenessAllocationDecider.CLUSTER_ROUTING_ALLOCATION_AWARENESS_ATTRIBUTE_SETTING,
            AwarenessAllocationDecider.CLUSTER_ROUTING_ALLOCATION_AWARENESS_FORCE_GROUP_SETTING));
        List<AllocationDecider> list = List.of(
            new MaxRetryAllocationDecider(),
            new ReplicaAfterPrimaryActiveAllocationDecider(),
            new FilterAllocationDecider(merged, cs),
            new SameShardAllocationDecider(merged, cs),
            new AwarenessAllocationDecider(merged, cs));
        AllocationDeciders deciders = new AllocationDeciders(list);
        out.println("case " + name);
        out.println("before " + AllocationRecordings.hex(AllocationRecordings.bytes(state)));
        List<String> dataNodes = new ArrayList<>(state.nodes().getDataNodes().keySet());
        Collections.sort(dataNodes);
        for (IndexRoutingTable irt : state.routingTable()) {
            for (int s = 0; s < irt.shards().size(); s++) {
                List<ShardRouting> copies = irt.shard(s).shards();
                for (int pos = 0; pos < copies.size(); pos++) {
                    ShardRouting copy = copies.get(pos);
                    RoutingAllocation off = allocation(deciders, state, false);
                    RoutingAllocation on = allocation(deciders, state, true);
                    write("alone", copy, pos, "-", deciders.canAllocate(copy, off), deciders.canAllocate(copy, on));
                    for (String n : dataNodes) {
                        write("allocate", copy, pos, n, deciders.canAllocate(copy, off.routingNodes().node(n), off),
                            deciders.canAllocate(copy, on.routingNodes().node(n), on));
                    }
                    if (copy.assignedToNode()) {
                        String n = copy.currentNodeId();
                        write("remain", copy, pos, n, deciders.canRemain(copy, off.routingNodes().node(n), off),
                            deciders.canRemain(copy, on.routingNodes().node(n), on));
                    }
                }
            }
        }
        out.println("end");
    }

    static RoutingAllocation allocation(AllocationDeciders deciders, ClusterState state, boolean debug) {
        RoutingAllocation a = new RoutingAllocation(deciders, new RoutingNodes(state, false), state, ClusterInfo.EMPTY,
            SnapshotShardSizeInfo.EMPTY, 1_000_000_000_000L);
        a.setDebugMode(debug ? RoutingAllocation.DebugMode.ON : RoutingAllocation.DebugMode.OFF);
        return a;
    }

    static Settings cluster(String... kv) {
        Settings.Builder b = Settings.builder();
        for (int i = 0; i < kv.length; i += 2) b.put(kv[i], kv[i + 1]);
        return b.build();
    }

    void record() throws Exception {
        List<DiscoveryNode> zoned = List.of(
            data("n1", 11, "h1", "10.0.0.11", "zone=a", "rack=r1"),
            data("n2", 12, "h2", "10.0.0.12", "zone=b", "rack=r1"),
            data("n3", 13, "h3", "10.0.0.13", "zone=c", "rack=r2"),
            data("n4", 14, "h4", "10.0.0.14", "zone=a"));
        AllocationRecordings.Idx three = new AllocationRecordings.Idx("i", 1, 2)
            .c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0").c(0, null, false, 'U', null).sync(0, "p0", "r0").term(0, 1);

        record("no_settings", state(Settings.EMPTY, zoned, three));
        record("cluster_filters", state(cluster(
            "cluster.routing.allocation.exclude._name", "n2",
            "cluster.routing.allocation.include.zone", "a,b",
            "cluster.routing.allocation.require._ip", "10.0.0.*"), zoned, three));
        record("cluster_filter_ips", state(cluster(
            "cluster.routing.allocation.require._host_ip", "10.0.0.1*",
            "cluster.routing.allocation.exclude._publish_ip", "10.0.0.13,10.0.0.99",
            "cluster.routing.allocation.include._host", "h1,h2,h4"), zoned, three));
        record("index_filters", state(Settings.EMPTY, zoned, new AllocationRecordings.Idx("i", 1, 2)
            .c(0, "n1", true, 'S', "p0").c(0, null, false, 'U', null).c(0, null, false, 'U', null).sync(0, "p0").term(0, 1)
            .set("index.routing.allocation.require.rack", "r1")
            .set("index.routing.allocation.require._tier", "hot")
            .set("index.routing.allocation.include._id", "n1,n2,n4")
            .set("index.routing.allocation.exclude.zone", "b")));
        record("index_filter_names", state(Settings.EMPTY, zoned, new AllocationRecordings.Idx("i", 1, 1)
            .c(0, "n3", true, 'S', "p0").c(0, null, false, 'U', null).sync(0, "p0").term(0, 1)
            .set("index.routing.allocation.include._name", "n*")
            .set("index.routing.allocation.exclude._ip", "10.0.0.14")));
        record("awareness", state(cluster("cluster.routing.allocation.awareness.attributes", "zone"), zoned, three));
        record("awareness_two_attributes", state(cluster("cluster.routing.allocation.awareness.attributes", "zone,rack"),
            zoned, three));
        record("awareness_forced", state(cluster(
            "cluster.routing.allocation.awareness.attributes", "zone",
            "cluster.routing.allocation.awareness.force.zone.values", "a,b,d"), zoned, three));
        record("awareness_excluded_node", state(cluster(
            "cluster.routing.allocation.awareness.attributes", "zone",
            "cluster.routing.allocation.exclude._id", "n3"), zoned, three));
        record("awareness_auto_expand", state(cluster("cluster.routing.allocation.awareness.attributes", "zone"), zoned,
            new AllocationRecordings.Idx("i", 1, 2).c(0, "n1", true, 'S', "p0").c(0, null, false, 'U', null)
                .c(0, null, false, 'U', null).sync(0, "p0").term(0, 1).set("index.auto_expand_replicas", "0-all")));
        record("awareness_relocating", state(cluster("cluster.routing.allocation.awareness.attributes", "zone"), zoned,
            new AllocationRecordings.Idx("i", 1, 2).r(0, "n1", true, "p0", "n4", "x0").c(0, "n2", false, 'S', "r0")
                .c(0, null, false, 'U', null).sync(0, "p0", "r0").term(0, 1)));
        List<DiscoveryNode> plain = new ArrayList<>(zoned);
        plain.add(data("n5", 15, "h5", "10.0.0.15"));
        record("awareness_node_without_attribute", state(cluster("cluster.routing.allocation.awareness.attributes", "zone"),
            plain, three));
        List<DiscoveryNode> sharedHosts = List.of(
            data("n1", 11, "h1", "10.0.0.11"),
            data("n2", 12, "h1", "10.0.0.11"),
            data("n3", 13, "h3", ""),
            data("n4", 14, "h3", ""));
        AllocationRecordings.Idx hosted = new AllocationRecordings.Idx("i", 1, 3)
            .c(0, "n1", true, 'S', "p0").c(0, "n3", false, 'S', "r0").c(0, null, false, 'U', null).c(0, null, false, 'U', null)
            .sync(0, "p0", "r0").term(0, 1);
        record("same_host_off", state(Settings.EMPTY, sharedHosts, hosted));
        record("same_host_on", state(cluster("cluster.routing.allocation.same_shard.host", "true"), sharedHosts, hosted));
        record("replica_before_primary_active", state(Settings.EMPTY, zoned, new AllocationRecordings.Idx("i", 1, 1)
            .c(0, "n1", true, 'I', "p0").c(0, null, false, 'U', null)));
        AllocationRecordings.Idx failing = new AllocationRecordings.Idx("i", 2, 1).set("index.allocation.max_retries", "3");
        failing.copies.add(failedCopy(failing, 0, true, 2));
        failing.copies.add(failedCopy(failing, 0, false, 3));
        failing.copies.add(failedCopy(failing, 1, true, 4));
        failing.c(1, null, false, 'U', null);
        failing.sync(0, "p0").sync(1, "p1");
        record("max_retry", state(Settings.EMPTY, zoned, failing));
        AllocationRecordings.Idx shrunk = new AllocationRecordings.Idx("i", 1, 0)
            .set("index.routing.allocation.initial_recovery._id", "n1,n4");
        shrunk.copies.add(shrunkCopy(shrunk, 0));
        record("shrink_initial_recovery", state(Settings.EMPTY, zoned, shrunk));
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("deciders.txt"), StandardCharsets.UTF_8))) {
            new DeciderRecordings(out).record();
        }
    }
}
