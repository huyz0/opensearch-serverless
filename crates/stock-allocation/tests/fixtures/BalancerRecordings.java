package org.opensearch.cluster.routing;

import org.opensearch.cluster.node.DiscoveryNodeRole;

import org.opensearch.Version;

import java.io.PrintWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

import com.carrotsearch.randomizedtesting.RandomizedContext;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.ClusterInfo;
import org.opensearch.cluster.EmptyClusterInfoService;
import org.opensearch.cluster.metadata.IndexMetadata;
import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.routing.allocation.AllocationService;
import org.opensearch.cluster.routing.allocation.FailedShard;
import org.opensearch.cluster.routing.allocation.allocator.BalancedShardsAllocator;
import org.opensearch.cluster.routing.allocation.decider.AllocationDeciders;
import org.opensearch.common.settings.ClusterSettings;
import org.opensearch.common.settings.Settings;
import org.opensearch.snapshots.SnapshotShardSizeInfo;

/**
 * Records what OpenSearch 3.10.0's AllocationService with its deciders
 * (all of ClusterModule's but the disk thresholds) and the balanced
 * allocator makes of given states: reroutes, started copies, failed
 * copies and departed nodes, with a gateway that places nothing. Each
 * call starts the stand-in randomness from seed 42, so its shuffles can
 * be drawn again. Chains reroute, start every initializing copy, and
 * reroute again until nothing initializes.
 */
public final class BalancerRecordings {
    static final long SEED = 42;

    final PrintWriter out;
    int cases;

    BalancerRecordings(PrintWriter out) {
        this.out = out;
    }

    /** The service as a node holds it once the state's cluster settings were applied. */
    static AllocationService service(Settings merged) {
        ClusterSettings cs = new ClusterSettings(Settings.EMPTY, ClusterSettings.BUILT_IN_CLUSTER_SETTINGS);
        AllocationDeciders deciders = new AllocationDeciders(DeciderRecordings.stock(Settings.EMPTY, cs));
        BalancedShardsAllocator balancer = new BalancedShardsAllocator(Settings.EMPTY, cs);
        cs.applySettings(merged);
        AllocationService s = new AllocationService(
            deciders,
            balancer,
            () -> currentInfo,
            () -> SnapshotShardSizeInfo.EMPTY,
            new org.opensearch.cluster.ClusterManagerMetrics(org.opensearch.telemetry.metrics.noop.NoopMetricsRegistry.INSTANCE)
        );
        s.setExistingShardsAllocators(Collections.singletonMap("gateway_allocator", new AllocationRecordings.NoopGateway()));
        return s;
    }

    /** The disk usages and shard sizes the next calls see, or none. */
    static DeciderRecordings.Info disk;
    static ClusterInfo currentInfo = ClusterInfo.EMPTY;

    void chainWith(String name, ClusterState s, int steps, DeciderRecordings.Info info) throws Exception {
        disk = info;
        try {
            chain(name, s, steps);
        } finally {
            disk = null;
        }
    }

    static ClusterState fresh(ClusterState s) throws Exception {
        return AllocationRecordings.readBack(AllocationRecordings.bytes(s));
    }

    void emit(String name, String op, List<String> args, ClusterState before, ClusterState after, long t0, long t1) throws Exception {
        cases++;
        out.println("case " + name);
        out.println("op " + op);
        for (String a : args) out.println("arg " + a);
        out.println("before " + AllocationRecordings.hex(AllocationRecordings.bytes(before)));
        if (disk != null) for (String line : disk.lines) out.println("info " + line);
        out.println("after " + AllocationRecordings.hex(AllocationRecordings.bytes(after)));
        out.println("millis " + t0 + " " + t1);
        out.println("end");
    }

    ClusterState reroute(String name, ClusterState state) throws Exception {
        ClusterState before = fresh(state);
        currentInfo = disk == null ? ClusterInfo.EMPTY : disk.build(before);
        AllocationService s = service(before.metadata().settings());
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = s.reroute(before, "test");
        long t1 = System.currentTimeMillis();
        emit(name, "reroute", List.of(), before, after, t0, t1);
        return after;
    }

    /** Starts every initializing copy; null when none is. */
    ClusterState startAll(String name, ClusterState state) throws Exception {
        ClusterState before = fresh(state);
        List<ShardRouting> init = new RoutingNodes(before, false).shardsWithState(ShardRoutingState.INITIALIZING);
        if (init.isEmpty()) return null;
        List<String> args = new ArrayList<>();
        for (ShardRouting r : init) args.add("started " + r.getIndexName() + " " + r.id() + " " + r.allocationId().getId());
        currentInfo = disk == null ? ClusterInfo.EMPTY : disk.build(before);
        AllocationService s = service(before.metadata().settings());
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = s.applyStartedShards(before, init);
        long t1 = System.currentTimeMillis();
        emit(name, "started", args, before, after, t0, t1);
        return after;
    }

    /** Fails the copy of `index`/`shard` on `node`, marking it stale or not. */
    ClusterState fail(String name, ClusterState state, String index, int shard, String node, boolean stale) throws Exception {
        ClusterState before = fresh(state);
        ShardRouting copy = null;
        for (ShardRouting r : before.routingTable().index(index).shard(shard).shards()) {
            if (node.equals(r.currentNodeId())) copy = r;
        }
        if (copy == null) throw new IllegalStateException("no copy of " + index + "/" + shard + " on " + node);
        currentInfo = disk == null ? ClusterInfo.EMPTY : disk.build(before);
        AllocationService s = service(before.metadata().settings());
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = s.applyFailedShards(before, List.of(new FailedShard(copy, "boom", null, stale)), List.of());
        long t1 = System.currentTimeMillis();
        emit(name, "failed", List.of("failed " + index + " " + shard + " " + copy.allocationId().getId() + " " + (stale ? 1 : 0)
            + " boom"), before, after, t0, t1);
        return after;
    }

    /** Fails the copies of `index`/`shard` on `first` and `second` in one call, neither stale. */
    ClusterState failBoth(String name, ClusterState state, String index, int shard, String first, String second) throws Exception {
        ClusterState before = fresh(state);
        List<FailedShard> failed = new ArrayList<>();
        List<String> args = new ArrayList<>();
        for (String node : List.of(first, second)) {
            for (ShardRouting r : before.routingTable().index(index).shard(shard).shards()) {
                if (node.equals(r.currentNodeId())) {
                    failed.add(new FailedShard(r, "boom", null, false));
                    args.add("failed " + index + " " + shard + " " + r.allocationId().getId() + " 0 boom");
                }
            }
        }
        currentInfo = disk == null ? ClusterInfo.EMPTY : disk.build(before);
        AllocationService s = service(before.metadata().settings());
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = s.applyFailedShards(before, failed, List.of());
        long t1 = System.currentTimeMillis();
        emit(name, "failed", args, before, after, t0, t1);
        return after;
    }

    ClusterState dead(String name, ClusterState state, String... gone) throws Exception {
        ClusterState before = fresh(AllocationRecordings.without(state, gone));
        currentInfo = disk == null ? ClusterInfo.EMPTY : disk.build(before);
        AllocationService s = service(before.metadata().settings());
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = s.disassociateDeadNodes(before, false, "test");
        long t1 = System.currentTimeMillis();
        emit(name, "dead", List.of(), before, after, t0, t1);
        return after;
    }

    /** Reroutes and starts in turn until nothing initializes (at most `steps` reroutes). */
    ClusterState chain(String name, ClusterState s, int steps) throws Exception {
        for (int k = 0; k < steps; k++) {
            s = reroute(name + "_r" + k, s);
            ClusterState started = startAll(name + "_s" + k, s);
            if (started == null) return s;
            s = started;
        }
        return s;
    }

    static AllocationRecordings.Idx fresh(String name, int shards, int replicas) throws Exception {
        AllocationRecordings.Idx i = new AllocationRecordings.Idx(name, shards, replicas);
        for (int s = 0; s < shards; s++) {
            i.c(s, null, true, 'U', null);
            for (int r = 0; r < replicas; r++) i.c(s, null, false, 'U', null);
        }
        return i;
    }

    /** Started copies: primaries round-robin over `nodes` from the first, replicas on the following ones. */
    static AllocationRecordings.Idx placed(String name, int shards, int replicas, String... nodes) throws Exception {
        AllocationRecordings.Idx i = new AllocationRecordings.Idx(name, shards, replicas);
        for (int s = 0; s < shards; s++) {
            List<String> ids = new ArrayList<>();
            for (int c = 0; c <= replicas; c++) {
                String id = name + "-" + s + "-" + c;
                i.c(s, nodes[(s + c) % nodes.length], c == 0, 'S', id);
                ids.add(id);
            }
            i.sync(s, ids.toArray(new String[0])).term(s, 1);
        }
        return i;
    }

    /** Started copies: every primary on `primaries`, its one replica on `replicas`. */
    static AllocationRecordings.Idx stacked(String name, int shards, String primaries, String replicas) throws Exception {
        AllocationRecordings.Idx i = new AllocationRecordings.Idx(name, shards, 1);
        for (int s = 0; s < shards; s++) {
            i.c(s, primaries, true, 'S', name + "-" + s + "-p").c(s, replicas, false, 'S', name + "-" + s + "-r")
                .sync(s, name + "-" + s + "-p", name + "-" + s + "-r").term(s, 1);
        }
        return i;
    }

    static List<DiscoveryNode> nodes(int n) throws Exception {
        List<DiscoveryNode> out = new ArrayList<>();
        for (int k = 1; k <= n; k++) out.add(AllocationRecordings.node("n" + k, 10 + k, false));
        return out;
    }

    static List<DiscoveryNode> zoned(int n, int zones) throws Exception {
        List<DiscoveryNode> out = new ArrayList<>();
        for (int k = 1; k <= n; k++) {
            out.add(DeciderRecordings.data("n" + k, 10 + k, "h" + k, "10.0.0." + (10 + k), "zone=z" + (k % zones)));
        }
        return out;
    }

    static ClusterState state(Settings cluster, List<DiscoveryNode> nodes, AllocationRecordings.Idx... indices) throws Exception {
        return DeciderRecordings.state(cluster, nodes, indices);
    }

    static Settings cluster(String... kv) {
        return DeciderRecordings.cluster(kv);
    }

    static ClusterState withNodes(ClusterState s, List<DiscoveryNode> more) throws Exception {
        org.opensearch.cluster.node.DiscoveryNodes.Builder b = org.opensearch.cluster.node.DiscoveryNodes.builder(s.nodes());
        for (DiscoveryNode n : more) b.add(n);
        return fresh(ClusterState.builder(s).nodes(b).build());
    }

    static ClusterState withSettings(ClusterState s, Settings cluster) throws Exception {
        Metadata md = Metadata.builder(s.metadata()).persistentSettings(cluster).build();
        return fresh(ClusterState.builder(s).metadata(md).build());
    }

    void record() throws Exception {
        Settings none = Settings.EMPTY;

        // New indices placed from nothing, primaries first, then replicas once primaries start.
        chain("new_index", state(none, nodes(3), fresh("i", 3, 1)), 4);
        chain("two_new_indices", state(none, nodes(4), fresh("a", 5, 1), fresh("b", 2, 2)), 4);
        chain("many_shards_throttled", state(none, nodes(2), fresh("big", 12, 0)), 5);
        chain("twenty_nodes", state(none, nodes(20), fresh("wide", 24, 1), fresh("narrow", 3, 0)), 4);
        chain("priorities", state(none, nodes(3),
            fresh("low", 2, 1).set("index.priority", "1"),
            fresh("high", 2, 1).set("index.priority", "9"),
            fresh("newer", 2, 0).set("index.creation_date", "1700000000999"),
            fresh("older", 2, 0).set("index.creation_date", "1700000000000")), 4);
        chain("no_data_nodes", state(none, nodes(0), fresh("i", 2, 1)), 1);
        chain("single_node", state(none, nodes(1), fresh("i", 3, 1)), 3);
        chain("zones", state(cluster("cluster.routing.allocation.awareness.attributes", "zone"), zoned(6, 3),
            fresh("i", 4, 2)), 4);
        chain("zones_forced", state(cluster("cluster.routing.allocation.awareness.attributes", "zone",
            "cluster.routing.allocation.awareness.force.zone.values", "z0,z1,z2"), zoned(4, 2), fresh("i", 3, 2)), 4);
        chain("shards_per_node", state(none, nodes(3), fresh("i", 6, 1).set("index.routing.allocation.total_shards_per_node", "3")), 4);
        chain("allocation_disabled", state(cluster("cluster.routing.allocation.enable", "primaries"), nodes(3), fresh("i", 3, 1)), 3);
        chain("prefer_primary", state(cluster("cluster.routing.allocation.balance.prefer_primary", "true"), nodes(4),
            fresh("i", 8, 1)), 4);

        // Rebalance onto nodes that joined.
        ClusterState packed = state(none, nodes(2), placed("a", 6, 1, "n1", "n2"), placed("b", 4, 0, "n1"));
        chain("rebalance_new_nodes", withNodes(packed, List.of(
            AllocationRecordings.node("n3", 13, false), AllocationRecordings.node("n4", 14, false))), 8);
        chain("rebalance_concurrent_4", withSettings(withNodes(packed, List.of(
            AllocationRecordings.node("n3", 13, false), AllocationRecordings.node("n4", 14, false))),
            cluster("cluster.routing.allocation.cluster_concurrent_rebalance", "4")), 6);
        chain("rebalance_threshold", withSettings(withNodes(packed, List.of(AllocationRecordings.node("n3", 13, false))),
            cluster("cluster.routing.allocation.balance.threshold", "3.5")), 4);
        chain("rebalance_index_heavy", withSettings(withNodes(packed, List.of(AllocationRecordings.node("n3", 13, false))),
            cluster("cluster.routing.allocation.balance.index", "0.9", "cluster.routing.allocation.balance.shard", "0.1")), 6);
        chain("rebalance_primaries", withSettings(withNodes(state(none, nodes(2), placed("p", 6, 1, "n1", "n2")),
            List.of(AllocationRecordings.node("n3", 13, false))),
            cluster("cluster.routing.allocation.balance.prefer_primary", "true",
                "cluster.routing.allocation.rebalance.primary.enable", "true")), 6);
        chain("rebalance_blocked_by_unassigned", withNodes(state(none, nodes(2), placed("a", 6, 1, "n1", "n2"), placed("b", 4, 0, "n1"),
            fresh("stuck", 1, 0).set("index.routing.allocation.require._name", "nowhere")),
            List.of(AllocationRecordings.node("n3", 13, false))), 2);
        chain("rebalance_off", withSettings(withNodes(packed, List.of(AllocationRecordings.node("n3", 13, false))),
            cluster("cluster.routing.allocation.rebalance.enable", "none")), 2);

        // Moves off a node the filter now excludes, by each strategy.
        ClusterState spread = state(none, nodes(4), placed("a", 4, 1, "n1", "n2", "n3", "n4"), placed("b", 3, 1, "n1", "n2", "n3"));
        chain("move_excluded", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n1")), 6);
        chain("move_primary_first", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n1,n2",
            "cluster.routing.allocation.shard_movement_strategy", "primary_first",
            "cluster.routing.allocation.node_concurrent_recoveries", "1")), 8);
        chain("move_replica_first", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n1,n2",
            "cluster.routing.allocation.shard_movement_strategy", "replica_first")), 8);
        chain("move_primary_first_deprecated", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n3",
            "cluster.routing.allocation.move.primary_first", "true")), 6);
        chain("move_nowhere", withSettings(state(none, nodes(2), placed("a", 2, 1, "n1", "n2")),
            cluster("cluster.routing.allocation.exclude._name", "n1")), 2);

        // Primaries first, one outgoing recovery a node: once one primary is throttled, primaries on other nodes still move.
        chain("move_primary_first_outgoing", withSettings(withNodes(spread, List.of(AllocationRecordings.node("n5", 15, false),
            AllocationRecordings.node("n6", 16, false))), cluster("cluster.routing.allocation.exclude._name", "n1,n2,n3",
            "cluster.routing.allocation.shard_movement_strategy", "primary_first",
            "cluster.routing.allocation.node_concurrent_outgoing_recoveries", "1")), 4);
        // A copy still initialising on an excluded node is not moved.
        AllocationRecordings.Idx starting = new AllocationRecordings.Idx("m", 2, 0);
        starting.c(0, "n1", true, 'I', "m-0").c(1, "n1", true, 'S', "m-1").sync(0, "m-0").sync(1, "m-1").term(0, 1).term(1, 1);
        AllocationRecordings.Idx recovering = new AllocationRecordings.Idx("r", 1, 1);
        recovering.c(0, "n2", true, 'S', "r-p").c(0, "n1", false, 'I', "r-r").sync(0, "r-p").term(0, 1);
        chain("move_initializing", withSettings(state(none, nodes(3), starting, recovering),
            cluster("cluster.routing.allocation.exclude._name", "n1")), 1);
        // A node already sending a recovery throttles its primaries; primaries elsewhere still move, replicas wait.
        AllocationRecordings.Idx sending = new AllocationRecordings.Idx("s", 4, 0);
        sending.r(0, "n1", true, "s-0", "n4", "s-0r").c(1, "n1", true, 'S', "s-1").c(2, "n2", true, 'S', "s-2")
            .c(3, "n2", true, 'S', "s-3");
        for (int k = 0; k < 4; k++) sending.sync(k, "s-" + k).term(k, 1);
        AllocationRecordings.Idx copies = new AllocationRecordings.Idx("t", 2, 1);
        copies.c(0, "n3", true, 'S', "t-0").c(0, "n2", false, 'S', "t-0r").c(1, "n3", true, 'S', "t-1").c(1, "n1", false, 'S', "t-1r")
            .sync(0, "t-0", "t-0r").sync(1, "t-1", "t-1r").term(0, 1).term(1, 1);
        chain("move_primary_first_sending", withSettings(state(none, nodes(5), sending, copies),
            cluster("cluster.routing.allocation.exclude._name", "n1,n2",
                "cluster.routing.allocation.shard_movement_strategy", "primary_first",
                "cluster.routing.allocation.node_concurrent_outgoing_recoveries", "1")), 1);

        chain("move_two_excluded_one_at_a_time", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n1,n4",
            "cluster.routing.allocation.node_concurrent_incoming_recoveries", "1")), 8);

        chain("move_first_pair_one_at_a_time", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n1,n2",
            "cluster.routing.allocation.node_concurrent_incoming_recoveries", "1")), 8);
        chain("move_last_pair_one_at_a_time", withSettings(spread, cluster("cluster.routing.allocation.exclude._name", "n3,n4",
            "cluster.routing.allocation.node_concurrent_incoming_recoveries", "1")), 8);

        // Primary constraints: a node over the cluster's primary average (penalty
        // primary_constraint.threshold), over the index's primary average (a full penalty),
        // and primary rebalancing by the node's primaries alone, at a spread of three and of two.
        String pp = "cluster.routing.allocation.balance.prefer_primary";
        chain("primary_cluster_penalty", state(cluster(pp, "true"), nodes(2), stacked("o", 4, "n1", "n2"),
            placed("y", 1, 0, "n2"), fresh("x", 1, 0)), 2);
        chain("primary_cluster_penalty_zero", state(cluster(pp, "true",
            "cluster.routing.allocation.primary_constraint.threshold", "0"), nodes(2), stacked("o", 4, "n1", "n2"),
            placed("y", 1, 0, "n2"), fresh("x", 1, 0)), 2);
        chain("primary_index_penalty", state(cluster(pp, "true"), nodes(2), placed("h", 10, 0, "n2"),
            fresh("x", 4, 1)), 3);
        chain("primary_index_no_penalty", state(none, nodes(2), placed("h", 10, 0, "n2"), fresh("x", 4, 1)), 3);
        for (int n = 2; n <= 3; n++) {
            List<AllocationRecordings.Idx> few = new ArrayList<>();
            for (int k = 0; k < n; k++) few.add(stacked("s" + k, 1, "n1", "n2"));
            ClusterState base = state(none, nodes(3), few.toArray(new AllocationRecordings.Idx[0]));
            chain("primary_rebalance_spread_" + n, withSettings(base, cluster(pp, "true",
                "cluster.routing.allocation.rebalance.primary.enable", "true",
                "cluster.routing.allocation.rebalance.primary.buffer", "0.5")), 4);
            chain("primary_balance_spread_" + n, withSettings(base, cluster(pp, "true")), 4);
        }
        chain("primary_balance_index_spread", state(cluster(pp, "true"), nodes(3), stacked("q", 2, "n1", "n2")), 4);

        // Ties in placement: a node that says yes beats one that throttles at the same weight; a node
        // with none of the index (highest primary -1) against one with only a higher primary, in both orders.
        AllocationRecordings.Idx busy = new AllocationRecordings.Idx("a", 1, 0);
        busy.c(0, "n1", true, 'I', "a-0").sync(0, "a-0").term(0, 1);
        chain("tie_yes_over_throttle", state(cluster("cluster.routing.allocation.node_initial_primaries_recoveries", "1"),
            nodes(2), busy, placed("b", 1, 0, "n2"), fresh("x", 1, 0)), 1);
        for (String[] ab : new String[][] { { "n1", "n2" }, { "n2", "n1" } }) {
            AllocationRecordings.Idx half = new AllocationRecordings.Idx("x", 2, 1);
            half.c(0, null, true, 'U', null).c(0, null, false, 'U', null)
                .c(1, ab[1], true, 'S', "x-1").c(1, null, false, 'U', null).sync(1, "x-1").term(1, 1);
            chain("tie_highest_primary_" + ab[0], state(cluster("cluster.routing.allocation.balance.index", "0.5",
                "cluster.routing.allocation.balance.shard", "0.5"), nodes(2), placed("o", 2, 0, ab[0]), half), 1);
        }
        // A replica throttled on the one node it may go to: its sibling waits with it and the model
        // counts one copy there, so a later index's replica still finds that node lightest and throttles.
        AllocationRecordings.Idx first = new AllocationRecordings.Idx("e", 1, 1);
        first.c(0, "n1", true, 'S', "e-p").c(0, null, false, 'U', null).sync(0, "e-p").term(0, 1)
            .set("index.routing.allocation.exclude._name", "n3,n4");
        AllocationRecordings.Idx twins = new AllocationRecordings.Idx("d", 1, 2);
        twins.c(0, "n1", true, 'S', "d-p").c(0, null, false, 'U', null).c(0, null, false, 'U', null)
            .sync(0, "d-p").term(0, 1).set("index.routing.allocation.exclude._name", "n3,n4");
        AllocationRecordings.Idx later = new AllocationRecordings.Idx("c", 1, 1);
        later.c(0, "n3", true, 'S', "c-p").c(0, null, false, 'U', null).sync(0, "c-p").term(0, 1);
        chain("sibling_throttled", state(cluster("cluster.routing.allocation.node_initial_replicas_recoveries", "1"),
            nodes(4), first, twins, later, placed("o", 1, 0, "n1"), placed("w", 3, 0, "n4")), 1);
        // An index with no creation date sorts as created at -1, after one created at 0.
        chain("undated_index", state(cluster("cluster.routing.allocation.node_initial_primaries_recoveries", "1"), nodes(1),
            fresh("a_dated", 1, 0).set("index.creation_date", "0"), fresh("z_undated", 1, 0)), 1);
        // Edges: a spread just above the threshold, the per-index constraint, throttled copies the model counts.
        chain("threshold_edge", withSettings(withNodes(state(none, nodes(1), placed("e", 4, 0, "n1")),
            List.of(AllocationRecordings.node("n2", 12, false))),
            cluster("cluster.routing.allocation.balance.threshold", "1.9995")), 3);
        chain("index_constraint", withNodes(state(none, nodes(1), placed("other", 10, 0, "n1"), fresh("x", 2, 0)),
            List.of(AllocationRecordings.node("n2", 12, false))), 1);
        AllocationRecordings.Idx halfway = new AllocationRecordings.Idx("a", 4, 1);
        for (int s = 0; s < 4; s++) {
            halfway.c(s, "n" + (1 + s % 3), true, 'S', "a-" + s).c(s, null, false, 'U', null).sync(s, "a-" + s).term(s, 1);
        }
        chain("throttled_primaries_then_replicas", state(cluster("cluster.routing.allocation.node_initial_primaries_recoveries", "1"),
            nodes(3), halfway, fresh("b", 7, 0)), 1);

        // Failures and departures, then the reroutes after them.
        ClusterState healthy = state(none, nodes(3), placed("i", 3, 1, "n1", "n2", "n3"));
        chain("after_failed_replica", fail("fail_replica", healthy, "i", 0, "n2", false), 3);
        chain("after_failed_primary", fail("fail_primary", healthy, "i", 1, "n2", true), 3);
        // A primary and its initialising replica failed in one call: failing the primary fails the replica first,
        // and the replica's own entry still keeps its node out of the round.
        AllocationRecordings.Idx pair = new AllocationRecordings.Idx("i", 1, 1);
        pair.c(0, "n1", true, 'S', "p0").c(0, "n2", false, 'I', "r0").sync(0, "p0").term(0, 1);
        chain("after_failed_pair", failBoth("fail_pair", state(none, nodes(3), pair), "i", 0, "n1", "n2"), 3);
        ClusterState left = dead("node_left", healthy, "n3");
        chain("after_node_left", left, 4);
        ClusterState leftDelayed = dead("node_left_delayed", state(none, nodes(3),
            placed("d", 3, 1, "n1", "n2", "n3").set("index.unassigned.node_left.delayed_timeout", "1h")), "n3");
        chain("after_node_left_delayed", leftDelayed, 2);

        // Replica counts auto-expanded before the round: grown, shrunk (an unassigned replica first, else the
        // first replica), clamped to the range, and counted over the nodes the deciders let the index expand to.
        String auto = "index.auto_expand_replicas";
        chain("ae_grow", state(none, nodes(3), placed("i", 2, 1, "n1", "n2", "n3").set(auto, "0-all")), 3);
        chain("ae_two_indices", state(none, nodes(4), placed("a", 2, 1, "n1", "n2", "n3", "n4").set(auto, "0-all"),
            fresh("b", 3, 0).set(auto, "1-all"), fresh("c", 1, 0)), 4);
        AllocationRecordings.Idx gone = new AllocationRecordings.Idx("i", 2, 2);
        for (int s = 0; s < 2; s++) {
            gone.c(s, "n1", true, 'S', "i-" + s + "-p").c(s, "n2", false, 'S', "i-" + s + "-r").c(s, null, false, 'U', null)
                .sync(s, "i-" + s + "-p", "i-" + s + "-r").term(s, 1);
        }
        chain("ae_shrink_unassigned", state(none, nodes(2), gone.set(auto, "0-all")), 2);
        chain("ae_shrink_assigned", state(none, nodes(3), placed("i", 2, 2, "n1", "n2", "n3").set(auto, "0-1")), 2);
        chain("ae_to_zero", state(none, nodes(1), fresh("i", 2, 1).set(auto, "0-1")), 2);
        chain("ae_bounded", state(none, nodes(5), placed("i", 1, 1, "n1", "n2").set(auto, "1-3")), 3);
        chain("ae_filtered", state(none, nodes(4), placed("i", 1, 1, "n1", "n2")
            .set(auto, "0-all").set("index.routing.allocation.exclude._name", "n4")), 3);
        // A node left: its replica waits delayed, and the count shrinks by dropping that copy.
        chain("ae_node_left", dead("ae_node_left_dead", state(none, nodes(3), placed("i", 2, 2, "n1", "n2", "n3")
            .set(auto, "0-all")), "n3"), 2);
        // Search nodes are not counted, and a search replica is never the one dropped.
        List<DiscoveryNode> searching = List.of(
            DeciderRecordings.versioned("n1", 11, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            DeciderRecordings.versioned("n2", 12, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            DeciderRecordings.versioned("n3", 13, Version.V_3_10_0, DiscoveryNodeRole.DATA_ROLE),
            DeciderRecordings.versioned("s1", 21, Version.V_3_10_0, DiscoveryNodeRole.SEARCH_ROLE));
        AllocationRecordings.Idx grows = new AllocationRecordings.Idx("i", 1, 1).c(0, "n1", true, 'S', "p0")
            .c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1).set("index.number_of_search_replicas", "1").set(auto, "0-all");
        grows.copies.add(DeciderRecordings.searchCopy(grows, 0, "s1", "sr0"));
        chain("ae_search_nodes", state(none, searching, grows), 2);
        AllocationRecordings.Idx keeps = new AllocationRecordings.Idx("i", 1, 1).c(0, "n1", true, 'S', "p0")
            .c(0, "n2", false, 'S', "r0").sync(0, "p0", "r0").term(0, 1).set("index.number_of_search_replicas", "1").set(auto, "0-0");
        keeps.copies.add(DeciderRecordings.searchCopy(keeps, 0, null, null));
        chain("ae_search_kept", state(none, searching, keeps), 2);
        // A closed index is adapted only when verified before closing.
        // Disk thresholds: n1 past the high watermark, n2 between low and high (a fresh primary may still go there), n3 and
        // n4 with room; copies take their last known sizes.
        DeciderRecordings.Info filling = new DeciderRecordings.Info()
            .usage("n1", "/a", 40, "/a", 40, 1000).usage("n2", "/b", 120, "/b", 120, 1000)
            .usage("n3", "/c", 800, "/c", 800, 1000).usage("n4", "/d", 900, "/d", 900, 1000)
            .size("[d][0][r]", 100).size("[d][1][r]", 150).size("[d][2][r]", 300).size("[d][0][p]", 90);
        chainWith("disk_place", state(none, nodes(4), fresh("d", 3, 1)), 3, filling);
        // A full disk moves its copies off; the moves carry their sizes.
        DeciderRecordings.Info full = new DeciderRecordings.Info()
            .usage("n1", "/a", 40, "/b", 600, 1000).usage("n2", "/c", 500, "/c", 500, 1000)
            .usage("n3", "/d", 700, "/d", 700, 1000).usage("n4", "/e", 950, "/e", 950, 1000)
            .size("[m][0][p]", 30).size("[m][1][p]", 30).size("[m][2][p]", 30).size("[m][0][r]", 30)
            .path("m", 0, "m-0-0", "/a").path("m", 2, "m-2-1", "/a").path("m", 1, "m-1-1", "/x");
        chainWith("disk_move", state(none, nodes(4), placed("m", 3, 1, "n1", "n2", "n3")), 3, full);
        // Rebalancing onto joined nodes, the relocations sized.
        DeciderRecordings.Info sized = new DeciderRecordings.Info()
            .usage("n1", "/a", 500, "/a", 500, 1000).usage("n2", "/b", 500, "/b", 500, 1000)
            .usage("n3", "/c", 990, "/c", 990, 1000).usage("n4", "/d", 120, "/d", 120, 1000)
            .size("[a][0][p]", 11).size("[a][1][p]", 12).size("[a][2][p]", 13).size("[a][3][p]", 14)
            .size("[a][0][r]", 21).size("[a][1][r]", 22).size("[a][2][r]", 23).size("[a][3][r]", 24);
        chainWith("disk_rebalance", withNodes(state(none, nodes(2), placed("a", 4, 1, "n1", "n2")), List.of(
            AllocationRecordings.node("n3", 13, false), AllocationRecordings.node("n4", 14, false))), 4, sized);
        chain("ae_closed", closed(closed(state(none, nodes(3), placed("a", 1, 1, "n1", "n2").set(auto, "0-all")
            .set("index.verified_before_close", "true"), placed("b", 1, 1, "n1", "n2").set(auto, "0-all")), "a"), "b"), 2);
    }

    static ClusterState closed(ClusterState s, String name) throws Exception {
        IndexMetadata im = IndexMetadata.builder(s.metadata().index(name)).state(IndexMetadata.State.CLOSE).build();
        return fresh(ClusterState.builder(s).metadata(Metadata.builder(s.metadata()).put(im, false)).build());
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("balancer.txt"), StandardCharsets.UTF_8))) {
            BalancerRecordings r = new BalancerRecordings(out);
            r.record();
            System.err.println("cases: " + r.cases);
        }
    }
}
