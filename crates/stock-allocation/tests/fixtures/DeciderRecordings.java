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
import java.util.HashMap;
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
import org.opensearch.cluster.routing.allocation.decider.DiskThresholdDecider;
import org.opensearch.cluster.routing.allocation.DiskThresholdSettings;
import org.opensearch.cluster.DiskUsage;
import org.opensearch.cluster.routing.allocation.decider.FilterAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.MaxRetryAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ReplicaAfterPrimaryActiveAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.SameShardAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ConcurrentRecoveriesAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ClusterRebalanceAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ConcurrentRebalanceAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.NodeLoadAwareAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.RemoteStoreMigrationAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ShardsLimitAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.TargetPoolAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ThrottlingAllocationDecider;
import org.opensearch.cluster.deployment.Deployment;
import org.opensearch.cluster.deployment.DeploymentAllocationDecider;
import org.opensearch.cluster.deployment.DeploymentMetadata;
import org.opensearch.cluster.deployment.DeploymentState;
import org.opensearch.cluster.routing.allocation.decider.EnableAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.NodeVersionAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.RebalanceOnlyWhenActiveAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.ResizeAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.RestoreInProgressAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.SearchReplicaAllocationDecider;
import org.opensearch.cluster.routing.allocation.decider.SnapshotInProgressAllocationDecider;
import org.opensearch.common.settings.ClusterSettings;
import org.opensearch.common.settings.Settings;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.snapshots.SnapshotShardSizeInfo;
import org.opensearch.cluster.SnapshotsInProgress;
import org.opensearch.cluster.RestoreInProgress;
import org.opensearch.repositories.IndexId;
import org.opensearch.snapshots.Snapshot;
import org.opensearch.snapshots.SnapshotId;

/**
 * What 3.10.0's allocation deciders ported so far (in ClusterModule's order)
 * answer for every copy of a recorded state on every data node, and for the
 * round, each index and each node, debugging on (each decider's label, type
 * and explanation) and off (the type alone). Writes deciders.txt.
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

    /** A node with the given version and roles, no attributes. */
    static DiscoveryNode versioned(String id, int last, Version version, DiscoveryNodeRole... roles) throws Exception {
        TransportAddress address = new TransportAddress(InetAddress.getByAddress(new byte[] { 10, 0, 0, (byte) last }), 9300);
        return new DiscoveryNode(id, id, id + "-eph", "h" + last, "10.0.0." + last, address, Collections.emptyMap(),
            new HashSet<>(Arrays.asList(roles)), version);
    }

    /** A data node with remote segment and translog repositories. */
    static DiscoveryNode remote(String id, int last) throws Exception {
        TransportAddress address = new TransportAddress(InetAddress.getByAddress(new byte[] { 10, 0, 0, (byte) last }), 9300);
        Map<String, String> a = new TreeMap<>();
        a.put("remote_store.segment.repository", "seg");
        a.put("remote_store.translog.repository", "tl");
        return new DiscoveryNode(id, id, id + "-eph", "h" + last, "10.0.0." + last, address, a,
            new HashSet<>(Arrays.asList(DiscoveryNodeRole.DATA_ROLE)), Version.V_3_10_0);
    }

    /** An unassigned primary restoring from a snapshot taken by `version`. */
    static ShardRouting restoring(AllocationRecordings.Idx i, int shard, String restoreUuid, Version version) {
        UnassignedInfo ui = new UnassignedInfo(UnassignedInfo.Reason.NEW_INDEX_RESTORED, "restore_source[repo/snap]");
        RecoverySource rs = new RecoverySource.SnapshotRecoverySource(restoreUuid, new Snapshot("repo", new SnapshotId("snap", "snap-uuid")),
            version, new IndexId(i.index.getName(), "idx-id"));
        return new ShardRouting(new ShardId(i.index, shard), null, null, true, false, ShardRoutingState.UNASSIGNED, rs, ui, null, -1);
    }

    /** A search-only replica, unassigned or started on `node`. */
    static ShardRouting searchCopy(AllocationRecordings.Idx i, int shard, String node, String id) {
        UnassignedInfo ui = new UnassignedInfo(UnassignedInfo.Reason.INDEX_CREATED, null);
        if (node == null) {
            return new ShardRouting(new ShardId(i.index, shard), null, null, false, true, ShardRoutingState.UNASSIGNED,
                RecoverySource.EmptyStoreRecoverySource.INSTANCE, ui, null, -1);
        }
        return new ShardRouting(new ShardId(i.index, shard), node, null, false, true, ShardRoutingState.STARTED, null, null,
            AllocationId.newInitializing(id), -1);
    }

    static ClusterState snapshotting(ClusterState s, Index index, int shard, String node) throws Exception {
        Map<ShardId, SnapshotsInProgress.ShardSnapshotStatus> shards = new LinkedHashMap<>();
        shards.put(new ShardId(index, shard), new SnapshotsInProgress.ShardSnapshotStatus(node, "gen"));
        SnapshotsInProgress.Entry e = SnapshotsInProgress.startedEntry(new Snapshot("repo", new SnapshotId("snap", "snap-uuid")),
            false, false, List.of(new IndexId(index.getName(), "idx-id")), List.of(), 0L, 0L, shards, Map.of(), Version.V_3_10_0, false);
        ClusterState with = ClusterState.builder(s).putCustom(SnapshotsInProgress.TYPE, SnapshotsInProgress.of(List.of(e))).build();
        return AllocationRecordings.readBack(AllocationRecordings.bytes(with));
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
            String routingShards = s.get("index.number_of_routing_shards");
            if (routingShards != null) im.setRoutingNumShards(Integer.parseInt(routingShards));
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
        write(op, copy.getIndexName(), copy.id(), pos, node, off, on);
    }

    interface Question {
        Decision ask(RoutingAllocation a);
    }

    /** Writes a question's answers; one Java asserts it never asks (a started copy's canAllocate) is left out. */
    void ask(String op, String index, int shard, int pos, String node, Question q, RoutingAllocation off, RoutingAllocation on) {
        Decision a, b;
        try {
            a = q.ask(off);
            b = q.ask(on);
        } catch (AssertionError e) {
            skipped++;
            return;
        }
        write(op, index, shard, pos, node, a, b);
    }

    int skipped;

    void write(String op, String index, int shard, int pos, String node, Decision off, Decision on) {
        out.println("a " + op + " " + index + " " + shard + " " + pos + " " + node + " " + type(off) + " " + type(on));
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
            ConcurrentRecoveriesAllocationDecider.CLUSTER_ROUTING_ALLOCATION_CLUSTER_CONCURRENT_RECOVERIES_SETTING,
            EnableAllocationDecider.CLUSTER_ROUTING_ALLOCATION_ENABLE_SETTING,
            EnableAllocationDecider.CLUSTER_ROUTING_REBALANCE_ENABLE_SETTING,
            ClusterRebalanceAllocationDecider.CLUSTER_ROUTING_ALLOCATION_ALLOW_REBALANCE_SETTING,
            ConcurrentRebalanceAllocationDecider.CLUSTER_ROUTING_ALLOCATION_CLUSTER_CONCURRENT_REBALANCE_SETTING,
            ThrottlingAllocationDecider.CLUSTER_ROUTING_ALLOCATION_NODE_INITIAL_PRIMARIES_RECOVERIES_SETTING,
            ThrottlingAllocationDecider.CLUSTER_ROUTING_ALLOCATION_NODE_INITIAL_REPLICAS_RECOVERIES_SETTING,
            ThrottlingAllocationDecider.CLUSTER_ROUTING_ALLOCATION_NODE_CONCURRENT_RECOVERIES_SETTING,
            ThrottlingAllocationDecider.CLUSTER_ROUTING_ALLOCATION_NODE_CONCURRENT_INCOMING_RECOVERIES_SETTING,
            ThrottlingAllocationDecider.CLUSTER_ROUTING_ALLOCATION_NODE_CONCURRENT_OUTGOING_RECOVERIES_SETTING,
            ShardsLimitAllocationDecider.CLUSTER_TOTAL_SHARDS_PER_NODE_SETTING,
            ShardsLimitAllocationDecider.CLUSTER_TOTAL_PRIMARY_SHARDS_PER_NODE_SETTING,
            ShardsLimitAllocationDecider.CLUSTER_TOTAL_REMOTE_CAPABLE_SHARDS_PER_NODE_SETTING,
            NodeLoadAwareAllocationDecider.CLUSTER_ROUTING_ALLOCATION_LOAD_AWARENESS_PROVISIONED_CAPACITY_SETTING,
            NodeLoadAwareAllocationDecider.CLUSTER_ROUTING_ALLOCATION_LOAD_AWARENESS_SKEW_FACTOR_SETTING,
            NodeLoadAwareAllocationDecider.CLUSTER_ROUTING_ALLOCATION_LOAD_AWARENESS_ALLOW_UNASSIGNED_PRIMARIES_SETTING,
            NodeLoadAwareAllocationDecider.CLUSTER_ROUTING_ALLOCATION_LOAD_AWARENESS_FLAT_SKEW_SETTING,
            AwarenessAllocationDecider.CLUSTER_ROUTING_ALLOCATION_AWARENESS_ATTRIBUTE_SETTING,
            AwarenessAllocationDecider.CLUSTER_ROUTING_ALLOCATION_AWARENESS_FORCE_GROUP_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_DISK_THRESHOLD_ENABLED_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_WARM_DISK_THRESHOLD_ENABLED_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_LOW_DISK_WATERMARK_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_HIGH_DISK_WATERMARK_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_DISK_FLOOD_STAGE_WATERMARK_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_INCLUDE_RELOCATIONS_SETTING,
            DiskThresholdSettings.CLUSTER_ROUTING_ALLOCATION_REROUTE_INTERVAL_SETTING,
            DiskThresholdSettings.CLUSTER_CREATE_INDEX_BLOCK_AUTO_RELEASE,
            DiskThresholdSettings.INDEX_READ_BLOCK_AUTO_RELEASE,
            DiskThresholdSettings.INDEX_READ_BLOCK_AUTO_RELEASE_EXCLUDE_PATTERNS));
        List<AllocationDecider> list = stock(merged, cs);
        AllocationDeciders deciders = new AllocationDeciders(list);
        ignoringDisable = name.endsWith("_ignoring_disable");
        out.println("case " + name);
        out.println("before " + AllocationRecordings.hex(AllocationRecordings.bytes(state)));
        for (String line : pendingInfo) out.println("info " + line);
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
                        ask("allocate", copy.getIndexName(), copy.id(), pos, n,
                            a -> deciders.canAllocate(copy, a.routingNodes().node(n), a), off, on);
                    }
                    if (copy.assignedToNode()) {
                        String n = copy.currentNodeId();
                        write("remain", copy, pos, n, deciders.canRemain(copy, off.routingNodes().node(n), off),
                            deciders.canRemain(copy, on.routingNodes().node(n), on));
                        write("move_away", copy, pos, "-", deciders.canMoveAway(copy, off), deciders.canMoveAway(copy, on));
                    }
                    write("rebalance", copy, pos, "-", deciders.canRebalance(copy, off), deciders.canRebalance(copy, on));
                    if (copy.primary() && copy.unassigned()) {
                        for (String n : dataNodes) {
                            ask("force", copy.getIndexName(), copy.id(), pos, n,
                                a -> deciders.canForceAllocatePrimary(copy, a.routingNodes().node(n), a), off, on);
                        }
                    }
                }
            }
            for (String n : dataNodes) {
                RoutingAllocation off = allocation(deciders, state, false);
                RoutingAllocation on = allocation(deciders, state, true);
                IndexMetadata im = state.metadata().index(irt.getIndex());
                write("index_on", im.getIndex().getName(), -1, -1, n, deciders.canAllocate(im, off.routingNodes().node(n), off),
                    deciders.canAllocate(im, on.routingNodes().node(n), on));
                write("expand", im.getIndex().getName(), -1, -1, n,
                    deciders.shouldAutoExpandToNode(im, state.nodes().get(n), off),
                    deciders.shouldAutoExpandToNode(im, state.nodes().get(n), on));
            }
        }
        RoutingAllocation off = allocation(deciders, state, false);
        RoutingAllocation on = allocation(deciders, state, true);
        write("round_rebalance", "-", -1, -1, "-", deciders.canRebalance(off), deciders.canRebalance(on));
        write("move_any", "-", -1, -1, "-", deciders.canMoveAnyShard(off), deciders.canMoveAnyShard(on));
        for (String n : dataNodes) {
            write("any_to_node", "-", -1, -1, n, deciders.canAllocateAnyShardToNode(off.routingNodes().node(n), off),
                deciders.canAllocateAnyShardToNode(on.routingNodes().node(n), on));
        }
        out.println("end");
    }

    /** ClusterModule's deciders but the warm disk threshold (remote-capable indices are refused), in its order. */
    static List<AllocationDecider> stock(Settings merged, ClusterSettings cs) {
        return List.of(
            new MaxRetryAllocationDecider(),
            new ResizeAllocationDecider(),
            new ReplicaAfterPrimaryActiveAllocationDecider(),
            new RebalanceOnlyWhenActiveAllocationDecider(),
            new ClusterRebalanceAllocationDecider(merged, cs),
            new ConcurrentRebalanceAllocationDecider(merged, cs),
            new ConcurrentRecoveriesAllocationDecider(merged, cs),
            new EnableAllocationDecider(merged, cs),
            new NodeVersionAllocationDecider(merged),
            new SnapshotInProgressAllocationDecider(),
            new RestoreInProgressAllocationDecider(),
            new FilterAllocationDecider(merged, cs),
            new SearchReplicaAllocationDecider(),
            new SameShardAllocationDecider(merged, cs),
            new DiskThresholdDecider(merged, cs),
            new ThrottlingAllocationDecider(merged, cs),
            new ShardsLimitAllocationDecider(merged, cs),
            new AwarenessAllocationDecider(merged, cs),
            new NodeLoadAwareAllocationDecider(merged, cs),
            new TargetPoolAllocationDecider(),
            new DeploymentAllocationDecider(),
            new RemoteStoreMigrationAllocationDecider(merged, cs));
    }

    /** The cluster info the next recorded case's rounds see. */
    static ClusterInfo info = ClusterInfo.EMPTY;

    /**
     * Disk usages and shard sizes for one case, written as `info` lines the replay reads: `least`/`most node path total
     * free`, `size key bytes`, `path index shard allocation-id path`, `reserved node path index shard bytes`.
     */
    static final class Info {
        final Map<String, DiskUsage> least = new HashMap<>(), most = new HashMap<>();
        final Map<String, Long> sizes = new HashMap<>();
        final List<String[]> paths = new ArrayList<>();
        final List<String[]> reserved = new ArrayList<>();
        final List<String> lines = new ArrayList<>();

        Info usage(String node, String leastPath, long leastFree, String mostPath, long mostFree, long total) {
            least.put(node, new DiskUsage(node, node, leastPath, total, leastFree));
            most.put(node, new DiskUsage(node, node, mostPath, total, mostFree));
            lines.add("least " + node + " " + leastPath + " " + total + " " + leastFree);
            lines.add("most " + node + " " + mostPath + " " + total + " " + mostFree);
            return this;
        }

        Info size(String key, long bytes) {
            sizes.put(key, bytes);
            lines.add("size " + key + " " + bytes);
            return this;
        }

        Info path(String index, int shard, String allocationId, String path) {
            paths.add(new String[] {index, Integer.toString(shard), allocationId, path});
            lines.add("path " + index + " " + shard + " " + allocationId + " " + path);
            return this;
        }

        /** The path of a relocating copy as its cancelled relocation leaves it (what stats name after a cancel). */
        Info pathCancelled(String index, int shard, String allocationId, String path) {
            paths.add(new String[] {index, Integer.toString(shard), allocationId, path, "c"});
            lines.add("pathc " + index + " " + shard + " " + allocationId + " " + path);
            return this;
        }

        /** The path of a relocating copy's target. */
        Info pathTarget(String index, int shard, String allocationId, String path) {
            paths.add(new String[] {index, Integer.toString(shard), allocationId, path, "t"});
            lines.add("patht " + index + " " + shard + " " + allocationId + " " + path);
            return this;
        }

        Info reserve(String node, String path, String index, int shard, long bytes) {
            reserved.add(new String[] {node, path, index, Integer.toString(shard), Long.toString(bytes)});
            lines.add("reserved " + node + " " + path + " " + index + " " + shard + " " + bytes);
            return this;
        }

        ClusterInfo build(ClusterState state) {
            Map<ShardRouting, String> routingToPath = new HashMap<>();
            for (String[] p : paths) {
                if (state.routingTable().index(p[0]) == null) continue;
                for (ShardRouting r : state.routingTable().index(p[0]).shard(Integer.parseInt(p[1])).shards()) {
                    if (r.allocationId() == null || r.allocationId().getId().equals(p[2]) == false) continue;
                    ShardRouting keyed = p.length < 5 ? r : p[4].equals("c") ? r.cancelRelocation() : r.getTargetRelocatingShard();
                    routingToPath.put(keyed, p[3]);
                }
            }
            Map<ClusterInfo.NodeAndPath, ClusterInfo.ReservedSpace.Builder> builders = new HashMap<>();
            for (String[] r : reserved) {
                Index index = state.metadata().index(r[2]).getIndex();
                builders.computeIfAbsent(new ClusterInfo.NodeAndPath(r[0], r[1]), k -> new ClusterInfo.ReservedSpace.Builder())
                    .add(new ShardId(index, Integer.parseInt(r[3])), Long.parseLong(r[4]));
            }
            Map<ClusterInfo.NodeAndPath, ClusterInfo.ReservedSpace> reservedSpace = new HashMap<>();
            builders.forEach((k, v) -> reservedSpace.put(k, v.build()));
            return new ClusterInfo(least, most, sizes, routingToPath, reservedSpace, Map.of());
        }
    }

    void record(String name, ClusterState state, Info disk) throws Exception {
        info = disk.build(state);
        pendingInfo = disk.lines;
        try {
            record(name, state);
        } finally {
            info = ClusterInfo.EMPTY;
            pendingInfo = List.of();
        }
    }

    static List<String> pendingInfo = List.of();

    /** Rounds of cases named `*_ignoring_disable` are reroute-command rounds. */
    static boolean ignoringDisable;

    static RoutingAllocation allocation(AllocationDeciders deciders, ClusterState state, boolean debug) {
        RoutingAllocation a = new RoutingAllocation(deciders, new RoutingNodes(state, false), state, info,
            SnapshotShardSizeInfo.EMPTY, 1_000_000_000_000L);
        a.setDebugMode(debug ? RoutingAllocation.DebugMode.ON : RoutingAllocation.DebugMode.OFF);
        a.ignoreDisable(ignoringDisable);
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
            .set("index.routing.allocation.initial_recovery._id", "n1,n4")
            .set("index.resize.source.name", "src").set("index.resize.source.uuid", "src-uuid");
        shrunk.copies.add(shrunkCopy(shrunk, 0));
        record("shrink_initial_recovery", state(Settings.EMPTY, zoned, shrunk));

        AllocationRecordings.Idx two = new AllocationRecordings.Idx("i", 2, 1)
            .c(0, null, true, 'U', null).c(0, null, false, 'U', null)
            .cx(1, null, true, 'U', null).c(1, null, false, 'U', null);
        record("enable_none", state(cluster("cluster.routing.allocation.enable", "none",
            "cluster.routing.rebalance.enable", "none"), zoned, three));
        record("enable_none_ignoring_disable", state(cluster("cluster.routing.allocation.enable", "none",
            "cluster.routing.rebalance.enable", "none"), zoned, three));
        record("enable_new_primaries", state(cluster("cluster.routing.allocation.enable", "new_primaries",
            "cluster.routing.rebalance.enable", "none"), zoned, two.set("index.routing.rebalance.enable", "primaries")));
        record("enable_index_primaries", state(cluster("cluster.routing.rebalance.enable", "replicas"), zoned,
            new AllocationRecordings.Idx("i", 1, 2).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0")
                .c(0, null, false, 'U', null).sync(0, "p0", "r0").term(0, 1)
                .set("index.routing.allocation.enable", "primaries").set("index.routing.rebalance.enable", "replicas")));
        record("enable_rebalance_index_none", state(cluster("cluster.routing.rebalance.enable", "none"), zoned,
            new AllocationRecordings.Idx("i", 1, 1).c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'S', "r0")
                .sync(0, "p0", "r0").term(0, 1).set("index.routing.rebalance.enable", "none")));
        record("concurrent_recoveries", state(cluster("cluster.routing.allocation.cluster_concurrent_recoveries", "1"), zoned,
            new AllocationRecordings.Idx("i", 1, 2).r(0, "n1", true, "p0", "n4", "x0").c(0, "n2", false, 'S', "r0")
                .c(0, null, false, 'U', null).sync(0, "p0", "r0").term(0, 1)));
        record("concurrent_recoveries_room", state(cluster("cluster.routing.allocation.cluster_concurrent_recoveries", "3"), zoned,
            new AllocationRecordings.Idx("i", 1, 2).r(0, "n1", true, "p0", "n4", "x0").c(0, "n2", false, 'S', "r0")
                .c(0, null, false, 'U', null).sync(0, "p0", "r0").term(0, 1)));

        List<DiscoveryNode> mixed = List.of(
            versioned("n1", 11, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            versioned("n2", 12, Version.V_3_9_0, DiscoveryNodeRole.DATA_ROLE),
            versioned("n3", 13, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE));
        AllocationRecordings.Idx versions = new AllocationRecordings.Idx("i", 2, 1)
            .c(0, "n1", true, 'S', "p0").c(0, null, false, 'U', null)
            .c(1, "n2", true, 'S', "p1").c(1, "n3", false, 'S', "r1").sync(0, "p0").sync(1, "p1", "r1").term(0, 1).term(1, 1);
        AllocationRecordings.Idx restored = new AllocationRecordings.Idx("r", 2, 0).sync(0).sync(1);
        restored.copies.add(restoring(restored, 0, "_no_api_", Version.V_3_10_0));
        restored.copies.add(restoring(restored, 1, "restore-uuid", Version.V_3_9_0));
        record("node_versions", state(Settings.EMPTY, mixed, versions, restored));
        AllocationRecordings.Idx restoring = new AllocationRecordings.Idx("r", 2, 0).sync(0).sync(1);
        restoring.copies.add(restoring(restoring, 0, "restore-uuid", Version.V_3_10_0));
        restoring.copies.add(restoring(restoring, 1, "restore-uuid", Version.V_3_10_0));
        ClusterState plainRestore = state(Settings.EMPTY, mixed, restoring);
        Map<ShardId, RestoreInProgress.ShardRestoreStatus> restoreShards = new LinkedHashMap<>();
        Index restoreIndex = plainRestore.metadata().index("r").getIndex();
        restoreShards.put(new ShardId(restoreIndex, 0), new RestoreInProgress.ShardRestoreStatus("n1"));
        restoreShards.put(new ShardId(restoreIndex, 1),
            new RestoreInProgress.ShardRestoreStatus("n1", RestoreInProgress.State.FAILURE, "broke"));
        RestoreInProgress restores = new RestoreInProgress.Builder().add(new RestoreInProgress.Entry("restore-uuid",
            new Snapshot("repo", new SnapshotId("snap", "snap-uuid")), RestoreInProgress.State.STARTED, List.of("r"),
            restoreShards)).build();
        record("restore_in_progress", AllocationRecordings.readBack(AllocationRecordings.bytes(
            ClusterState.builder(plainRestore).putCustom(RestoreInProgress.TYPE, restores).build())));
        record("node_versions_segment", state(cluster("index.replication.type", "SEGMENT"), mixed, versions));

        AllocationRecordings.Idx source = new AllocationRecordings.Idx("src", 1, 0).c(0, "n1", true, 'S', "s0").sync(0, "s0").term(0, 1);
        AllocationRecordings.Idx split = new AllocationRecordings.Idx("t", 2, 0)
            .set("index.resize.source.name", "src").set("index.resize.source.uuid", "src-uuid");
        split.copies.add(shrunkCopy(split, 0));
        split.copies.add(shrunkCopy(split, 1));
        AllocationRecordings.Idx orphan = new AllocationRecordings.Idx("u", 1, 0)
            .set("index.resize.source.name", "src").set("index.resize.source.uuid", "other-uuid");
        orphan.copies.add(shrunkCopy(orphan, 0));
        AllocationRecordings.Idx cloned = new AllocationRecordings.Idx("v", 1, 0)
            .set("index.resize.source.name", "src").set("index.resize.source.uuid", "src-uuid");
        cloned.copies.add(shrunkCopy(cloned, 0));
        record("resize", state(Settings.EMPTY, zoned, source, split, orphan, cloned));
        AllocationRecordings.Idx wide = new AllocationRecordings.Idx("src", 2, 0).c(0, "n1", true, 'S', "s0").c(1, "n2", true, 'S', "s1")
            .sync(0, "s0").sync(1, "s1").term(0, 1).term(1, 1).set("index.number_of_routing_shards", "8");
        AllocationRecordings.Idx wider = new AllocationRecordings.Idx("t", 4, 0)
            .set("index.resize.source.name", "src").set("index.resize.source.uuid", "src-uuid");
        for (int k = 0; k < 4; k++) wider.copies.add(shrunkCopy(wider, k));
        record("resize_split_two_to_four", state(Settings.EMPTY, zoned, wide, wider));
        AllocationRecordings.Idx inactiveSource = new AllocationRecordings.Idx("src", 1, 0).c(0, "n1", true, 'I', "s0");
        record("resize_source_inactive", state(Settings.EMPTY, zoned, inactiveSource, cloned));

        List<DiscoveryNode> searching = List.of(
            versioned("n1", 11, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            versioned("n2", 12, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            versioned("s1", 21, Version.V_3_10_0, DiscoveryNodeRole.SEARCH_ROLE),
            versioned("s2", 22, Version.V_3_10_0, DiscoveryNodeRole.SEARCH_ROLE));
        AllocationRecordings.Idx searchable = new AllocationRecordings.Idx("i", 1, 0).c(0, "n1", true, 'S', "p0")
            .sync(0, "p0").term(0, 1).set("index.number_of_search_replicas", "2");
        searchable.copies.add(searchCopy(searchable, 0, "s1", "sr0"));
        searchable.copies.add(searchCopy(searchable, 0, null, null));
        record("search_replicas", state(Settings.EMPTY, searching, searchable));

        // Disk thresholds. n1 has room, n2 sits between the low and high watermarks (its fullest path past the high one),
        // n3 is past the high watermark, n4 has no usage (the average stands in). A fresh empty primary may go past low.
        AllocationRecordings.Idx fresh = new AllocationRecordings.Idx("f", 1, 0).c(0, null, true, 'U', null);
        Info disks = new Info().usage("n1", "/a", 300, "/b", 500, 1000).usage("n2", "/x", 80, "/y", 120, 1000)
            .usage("n3", "/c", 50, "/c", 50, 1000).size("[i][0][r]", 200).size("[i][0][p]", 20)
            .path("i", 0, "p0", "/a").path("i", 0, "r0", "/x");
        record("disk_percent", state(Settings.EMPTY, zoned, three, fresh), disks);
        record("disk_bytes", state(cluster("cluster.routing.allocation.disk.watermark.low", "300b",
            "cluster.routing.allocation.disk.watermark.high", "200b",
            "cluster.routing.allocation.disk.watermark.flood_stage", "100b"), zoned, three, fresh), disks);
        record("disk_bytes_fresh_fits", state(cluster("cluster.routing.allocation.disk.watermark.low", "130b",
            "cluster.routing.allocation.disk.watermark.high", "100b",
            "cluster.routing.allocation.disk.watermark.flood_stage", "50b"), zoned, three, fresh), disks);
        record("disk_disabled", state(cluster("cluster.routing.allocation.disk.threshold_enabled", "false"), zoned, three, fresh),
            disks);
        record("disk_single_node", state(Settings.EMPTY, List.of(zoned.get(0)), fresh), disks);
        record("disk_single_node_enabled", state(cluster("cluster.routing.allocation.disk.watermark.enable_for_single_data_node",
            "true"), List.of(zoned.get(0)), fresh), new Info().usage("n1", "/a", 10, "/a", 10, 1000));
        // Relocations: r moves from n1 to n3; n3's reservation covers another shard; n2's reservation is past its free space.
        AllocationRecordings.Idx moving = new AllocationRecordings.Idx("r", 1, 0).r(0, "n1", true, "m0", "n3", "x0")
            .sync(0, "m0").term(0, 1);
        Info relocating = new Info().usage("n1", "/a", 150, "/b", 600, 1000).usage("n2", "/x", 400, "/x", 400, 1000)
            .usage("n3", "/c", 300, "/c", 300, 1000).usage("n4", "/d", 900, "/d", 900, 1000)
            .size("[r][0][p]", 100).size("[i][0][r]", 50).path("r", 0, "m0", "/a").path("i", 0, "p0", "/a")
            .path("i", 0, "r0", "/x")
            .reserve("n3", "/c", "i", 0, 60).reserve("n2", "/x", "i", 0, 5000);
        record("disk_relocating", state(Settings.EMPTY, zoned, three, moving), relocating);
        record("disk_relocating_ignored", state(cluster("cluster.routing.allocation.disk.include_relocations", "false"), zoned,
            three, moving), relocating);
        // Paths known only for the cancelled form of the leaving copy and for the target elsewhere on its node; the
        // target's own reservation covers it.
        Info paths = new Info().usage("n1", "/a", 150, "/b", 600, 1000).usage("n2", "/x", 400, "/x", 400, 1000)
            .usage("n3", "/c", 300, "/c", 300, 1000).usage("n4", "/d", 900, "/d", 900, 1000)
            .size("[r][0][p]", 100).pathCancelled("r", 0, "m0", "/a").pathTarget("r", 0, "m0", "/elsewhere");
        record("disk_relocating_paths", state(Settings.EMPTY, zoned, three, moving), paths);
        Info reserving = new Info().usage("n1", "/a", 150, "/b", 600, 1000).usage("n2", "/x", 400, "/x", 400, 1000)
            .usage("n3", "/c", 300, "/c", 300, 1000).usage("n4", "/d", 900, "/d", 900, 1000)
            .size("[r][0][p]", 100).reserve("n3", "/c", "r", 0, 40);
        record("disk_relocating_reserved", state(Settings.EMPTY, zoned, three, moving), reserving);
        // Every usage on a watermark exactly: n1 at the low one with room for the replica down to the high one, n2 at
        // the high one, n3 full. An existing primary is no fresh one.
        AllocationRecordings.Idx existing = new AllocationRecordings.Idx("e", 1, 0).cx(0, null, true, 'U', null)
            .sync(0, "e0").term(0, 1);
        AllocationRecordings.Idx full = new AllocationRecordings.Idx("g", 1, 0).c(0, "n3", true, 'S', "g0")
            .sync(0, "g0").term(0, 1);
        Info edges = new Info().usage("n1", "/a", 150, "/a", 150, 1000).usage("n2", "/x", 100, "/x", 100, 1000)
            .usage("n3", "/c", 0, "/c", 0, 1000).usage("n4", "/d", 900, "/d", 900, 1000)
            .size("[i][0][r]", 50).size("[i][0][p]", 50).path("i", 0, "p0", "/a").path("i", 0, "r0", "/x")
            .path("g", 0, "g0", "/c");
        record("disk_edges", state(Settings.EMPTY, zoned, three, fresh, existing, full), edges);
        record("disk_edges_bytes", state(cluster("cluster.routing.allocation.disk.watermark.low", "150b",
            "cluster.routing.allocation.disk.watermark.high", "100b",
            "cluster.routing.allocation.disk.watermark.flood_stage", "50b"), zoned, three, fresh, existing, full), edges);
        // A split target is as big as the source primary it reads.
        Info splitting = new Info().usage("n1", "/a", 650, "/a", 650, 1000).usage("n2", "/b", 650, "/b", 650, 1000)
            .usage("n3", "/c", 650, "/c", 650, 1000).usage("n4", "/d", 650, "/d", 650, 1000)
            .size("[src][0][p]", 600).size("[src][1][p]", 100);
        record("disk_resize", state(Settings.EMPTY, zoned, wide, wider), splitting);
        // A shrunk target is the sum of its source primaries; a clone, its one source primary.
        AllocationRecordings.Idx big = new AllocationRecordings.Idx("big", 4, 0);
        for (int k = 0; k < 4; k++) big.c(k, "n1", true, 'S', "b" + k).sync(k, "b" + k).term(k, 1);
        AllocationRecordings.Idx halved = new AllocationRecordings.Idx("w", 2, 0)
            .set("index.resize.source.name", "big").set("index.resize.source.uuid", "big-uuid");
        halved.copies.add(shrunkCopy(halved, 0));
        halved.copies.add(shrunkCopy(halved, 1));
        AllocationRecordings.Idx copied = new AllocationRecordings.Idx("v4", 4, 0)
            .set("index.resize.source.name", "big").set("index.resize.source.uuid", "big-uuid");
        for (int k = 0; k < 4; k++) copied.copies.add(shrunkCopy(copied, k));
        Info shrinking = new Info().usage("n1", "/a", 700, "/a", 700, 1000).usage("n2", "/b", 700, "/b", 700, 1000)
            .usage("n3", "/c", 700, "/c", 700, 1000).usage("n4", "/d", 700, "/d", 700, 1000)
            .size("[big][0][p]", 300).size("[big][1][p]", 320).size("[big][2][p]", 10).size("[big][3][p]", 20);
        record("disk_shrink", state(Settings.EMPTY, zoned, big, halved, copied), shrinking);

        AllocationRecordings.Idx busyA = new AllocationRecordings.Idx("a", 1, 0).c(0, "n1", true, 'I', "a0");
        AllocationRecordings.Idx busyB = new AllocationRecordings.Idx("b", 1, 2).c(0, "n2", true, 'S', "b0")
            .c(0, "n3", false, 'I', "b1").c(0, null, false, 'U', null).sync(0, "b0").term(0, 1);
        AllocationRecordings.Idx busyC = new AllocationRecordings.Idx("c", 1, 1).c(0, "n2", true, 'S', "c0").sync(0, "c0").term(0, 1);
        busyC.copies.add(failedCopy(busyC, 0, false, 1));
        AllocationRecordings.Idx busyD = new AllocationRecordings.Idx("d", 1, 0).c(0, null, true, 'U', null);
        AllocationRecordings.Idx busyE = new AllocationRecordings.Idx("e", 1, 1).r(0, "n2", true, "e0", "n4", "x0")
            .c(0, null, false, 'U', null).sync(0, "e0").term(0, 1);
        record("throttling", state(cluster(
            "cluster.routing.allocation.node_concurrent_recoveries", "1",
            "cluster.routing.allocation.node_initial_primaries_recoveries", "1",
            "cluster.routing.allocation.node_initial_replicas_recoveries", "1"), zoned, busyA, busyB, busyC, busyD, busyE));
        record("throttling_defaults", state(Settings.EMPTY, zoned, busyA, busyB, busyC, busyD, busyE));
        record("throttling_split_limits", state(cluster(
            "cluster.routing.allocation.node_concurrent_incoming_recoveries", "3",
            "cluster.routing.allocation.node_concurrent_outgoing_recoveries", "0"), zoned, busyA, busyB, busyC, busyD, busyE));

        AllocationRecordings.Idx limited = new AllocationRecordings.Idx("j", 2, 1)
            .c(0, "n1", true, 'S', "j0").c(0, null, false, 'U', null).c(1, "n2", true, 'S', "j1").c(1, "n1", false, 'S', "k1")
            .sync(0, "j0").sync(1, "j1", "k1").term(0, 1).term(1, 1)
            .set("index.routing.allocation.total_shards_per_node", "1")
            .set("index.routing.allocation.total_primary_shards_per_node", "1");
        record("shards_limit", state(cluster(
            "cluster.routing.allocation.total_shards_per_node", "2",
            "cluster.routing.allocation.total_primary_shards_per_node", "1"), zoned, three, limited));
        record("shards_limit_index_only", state(Settings.EMPTY, zoned, three, limited));

        record("rebalance_primaries_active", state(cluster("cluster.routing.allocation.allow_rebalance", "indices_primaries_active",
            "cluster.routing.allocation.cluster_concurrent_rebalance", "-1"), zoned, two));
        record("rebalance_primaries_inactive", state(cluster("cluster.routing.allocation.allow_rebalance", "indicesPrimariesActive"),
            zoned, busyA));
        record("rebalance_all_inactive", state(Settings.EMPTY, zoned, busyA));
        record("rebalance_always_throttled", state(cluster("cluster.routing.allocation.allow_rebalance", "always",
            "cluster.routing.allocation.cluster_concurrent_rebalance", "1"), zoned,
            new AllocationRecordings.Idx("i", 1, 2).r(0, "n1", true, "p0", "n4", "x0").c(0, "n2", false, 'S', "r0")
                .c(0, "n3", false, 'S', "r1").sync(0, "p0", "r0", "r1").term(0, 1)));

        List<DiscoveryNode> pools = List.of(
            versioned("n1", 11, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            versioned("w1", 31, Version.V_3_10_0, DiscoveryNodeRole.WARM_ROLE),
            versioned("w2", 32, Version.V_3_10_0, DiscoveryNodeRole.WARM_ROLE, DiscoveryNodeRole.DATA_ROLE));
        AllocationRecordings.Idx snapshotIndex = new AllocationRecordings.Idx("rs", 1, 1).c(0, "w1", true, 'S', "s0")
            .c(0, null, false, 'U', null).sync(0, "s0").term(0, 1).set("index.store.type", "remote_snapshot")
            .set("index.routing.allocation.total_remote_capable_shards_per_node", "1");
        AllocationRecordings.Idx localIndex = new AllocationRecordings.Idx("l", 1, 1).c(0, "n1", true, 'S', "l0")
            .c(0, "w2", false, 'S', "l1").sync(0, "l0", "l1").term(0, 1);
        record("target_pools", state(cluster("cluster.routing.allocation.total_remote_capable_shards_per_node", "2"), pools,
            snapshotIndex, localIndex));

        record("node_load", state(cluster("cluster.routing.allocation.load_awareness.provisioned_capacity", "4",
            "cluster.routing.allocation.load_awareness.skew_factor", "0"), zoned, three, limited));
        record("node_load_tight", state(cluster("cluster.routing.allocation.load_awareness.provisioned_capacity", "14"),
            zoned, three, limited));
        record("node_load_no_unassigned_primaries", state(cluster(
            "cluster.routing.allocation.load_awareness.provisioned_capacity", "8",
            "cluster.routing.allocation.load_awareness.skew_factor", "12.5",
            "cluster.routing.allocation.load_awareness.flat_skew", "3",
            "cluster.routing.allocation.load_awareness.allow_unassigned_primaries", "false"), zoned, two, limited));

        ClusterState plainTwo = state(Settings.EMPTY, zoned, two, three);
        Metadata deployed = Metadata.builder(plainTwo.metadata()).putCustom(DeploymentMetadata.TYPE,
            new DeploymentMetadata(Map.of("blue", new Deployment(DeploymentState.DRAIN, Map.of("zone", "a"))))).build();
        record("deployment", AllocationRecordings.readBack(AllocationRecordings.bytes(
            ClusterState.builder(plainTwo).metadata(deployed).build())));

        List<DiscoveryNode> migrating = List.of(
            remote("n1", 11), remote("n2", 12),
            versioned("n3", 13, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE));
        AllocationRecordings.Idx remoteIndex = new AllocationRecordings.Idx("ri", 1, 2).c(0, "n3", true, 'S', "p0")
            .c(0, null, false, 'U', null).c(0, null, false, 'U', null).sync(0, "p0").term(0, 1)
            .set("index.remote_store.enabled", "true").set("index.remote_store.segment.repository", "seg")
            .set("index.remote_store.translog.repository", "tl").set("index.replication.type", "SEGMENT");
        AllocationRecordings.Idx docrepIndex = new AllocationRecordings.Idx("di", 1, 1).c(0, "n1", true, 'S', "q0")
            .c(0, null, false, 'U', null).sync(0, "q0").term(0, 1);
        record("migration_none", state(cluster("cluster.remote_store.compatibility_mode", "mixed"), migrating, remoteIndex, docrepIndex));
        record("migration_to_remote", state(cluster("cluster.remote_store.compatibility_mode", "mixed",
            "cluster.migration.direction", "remote_store"), migrating, remoteIndex, docrepIndex));

        ClusterState plainThree = state(Settings.EMPTY, zoned, three);
        record("snapshot_in_progress", snapshotting(plainThree, plainThree.metadata().index("i").getIndex(), 0, "n1"));
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("deciders.txt"), StandardCharsets.UTF_8))) {
            DeciderRecordings r = new DeciderRecordings(out);
            r.record();
            System.err.println("questions Java asserts it never asks, left out: " + r.skipped);
        }
    }
}
