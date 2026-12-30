package org.opensearch.cluster.routing;

import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

import com.carrotsearch.randomizedtesting.RandomizedContext;
import org.opensearch.action.FailedNodeException;
import org.opensearch.cluster.ClusterName;
import org.opensearch.cluster.ClusterManagerMetrics;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.EmptyClusterInfoService;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.routing.allocation.AllocationService;
import org.opensearch.cluster.routing.allocation.ExistingShardsAllocator;
import org.opensearch.cluster.routing.allocation.allocator.BalancedShardsAllocator;
import org.opensearch.cluster.routing.allocation.decider.AllocationDeciders;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.ClusterSettings;
import org.opensearch.common.settings.Settings;
import org.opensearch.core.action.ActionListener;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.env.ShardLockObtainFailedException;
import org.opensearch.gateway.ShardsBatchGatewayAllocator;
import org.opensearch.gateway.TransportNodesGatewayStartedShardHelper.GatewayStartedShard;
import org.opensearch.gateway.TransportNodesListGatewayStartedShardsBatch;
import org.opensearch.gateway.TransportNodesListGatewayStartedShardsBatch.NodeGatewayStartedShardsBatch;
import org.opensearch.gateway.TransportNodesListGatewayStartedShardsBatch.NodesGatewayStartedShardsBatch;
import org.opensearch.indices.store.ShardAttributes;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataBatch;
import org.opensearch.snapshots.SnapshotShardSizeInfo;
import org.opensearch.telemetry.metrics.noop.NoopMetricsRegistry;
import org.opensearch.transport.ReceiveTimeoutTransportException;
import org.opensearch.Version;

/**
 * Records what OpenSearch 3.10.0's batch gateway allocator
 * (`ShardsBatchGatewayAllocator`) and the rest of `AllocationService`
 * make of copies recovering from their stores: the fetches it sends, the
 * batches it names, and each round's next state once canned answers came
 * back. The transport actions are stand-ins made without their
 * constructors whose `list` only records the call; an answer step hands
 * the recorded call its canned nodes' answers. One allocator lives
 * through each scenario, as on an elected manager.
 */
public final class GatewayRecordings {
    static final long SEED = 42;
    static GatewayRecordings current;

    final PrintWriter out;
    int cases;
    Recorded gateway;
    AllocationService service;
    final List<Listed> calls = new ArrayList<>();
    final List<String> lines = new ArrayList<>();
    final Set<String> known = new HashSet<>();
    final List<String> drawn = new ArrayList<>();
    int reroutes;

    GatewayRecordings(PrintWriter out) {
        this.out = out;
    }

    /** One `list` call: the shards asked about and whom. */
    static final class Listed {
        String batch;
        Map<ShardId, ShardAttributes> shards;
        DiscoveryNode[] nodes;
        ActionListener<NodesGatewayStartedShardsBatch> listener;
    }

    static final class StartedLister extends TransportNodesListGatewayStartedShardsBatch {
        StartedLister() {
            super(null, null, null, null, null, null, null, null);
        }

        @Override
        public void list(Map<ShardId, ShardAttributes> shards, DiscoveryNode[] nodes, ActionListener<NodesGatewayStartedShardsBatch> l) {
            current.listed("started", shards, nodes, l);
        }
    }

    static final class StoreLister extends TransportNodesListShardStoreMetadataBatch {
        StoreLister() {
            super(null, null, null, null, null, null, null);
        }

        @Override
        public void list(Map<ShardId, ShardAttributes> shards, DiscoveryNode[] nodes,
            ActionListener<TransportNodesListShardStoreMetadataBatch.NodesStoreFilesMetadataBatch> l) {
            current.listed("store", shards, nodes, null);
        }
    }

    static Object unconstructed(Class<?> c) throws Exception {
        Field f = Class.forName("sun.misc.Unsafe").getDeclaredField("theUnsafe");
        f.setAccessible(true);
        Object unsafe = f.get(null);
        return unsafe.getClass().getMethod("allocateInstance", Class.class).invoke(unsafe, c);
    }

    static final class Recorded extends ShardsBatchGatewayAllocator {
        Recorded(ClusterSettings cs) throws Exception {
            super((reason, priority, listener) -> current.reroutes++,
                (TransportNodesListGatewayStartedShardsBatch) unconstructed(StartedLister.class),
                (TransportNodesListShardStoreMetadataBatch) unconstructed(StoreLister.class),
                Settings.EMPTY, cs, new ClusterManagerMetrics(NoopMetricsRegistry.INSTANCE));
        }

        @Override
        protected Set<String> createAndUpdateBatches(org.opensearch.cluster.routing.allocation.RoutingAllocation allocation,
            boolean primary) {
            Set<String> ids = super.createAndUpdateBatches(allocation, primary);
            List<String> fresh = new ArrayList<>(ids);
            fresh.removeAll(current.known);
            fresh.sort(Comparator.comparingInt(GatewayRecordings::sequence));
            current.known.addAll(fresh);
            current.drawn.addAll(fresh);
            return ids;
        }

        Set<String> ids() {
            Set<String> ids = new HashSet<>(batchIdToStartedShardBatch.keySet());
            ids.addAll(batchIdToStoreShardBatch.keySet());
            return ids;
        }

        String batchOf(Set<ShardId> shards) {
            for (Map<String, ShardsBatch> m : List.of(batchIdToStartedShardBatch, batchIdToStoreShardBatch)) {
                for (Map.Entry<String, ShardsBatch> e : m.entrySet()) {
                    if (e.getValue().getBatchedShards().containsAll(shards)) return e.getKey();
                }
            }
            throw new IllegalStateException("no batch holds " + shards);
        }
    }

    void listed(String kind, Map<ShardId, ShardAttributes> shards, DiscoveryNode[] nodes,
        ActionListener<NodesGatewayStartedShardsBatch> l) {
        Listed c = new Listed();
        c.batch = gateway.batchOf(shards.keySet());
        c.shards = new LinkedHashMap<>(shards);
        c.nodes = nodes;
        c.listener = l;
        calls.add(c);
        StringBuilder s = new StringBuilder("fetch " + kind + " " + c.batch + " " + (calls.size() - 1) + " ");
        for (int k = 0; k < nodes.length; k++) s.append(k == 0 ? "" : ",").append(nodes[k].getId());
        s.append(" ");
        boolean first = true;
        for (Map.Entry<ShardId, ShardAttributes> e : shards.entrySet()) {
            ShardId id = e.getKey();
            s.append(first ? "" : ",").append(id.getIndexName()).append('/').append(id.getIndex().getUUID()).append('/')
                .append(id.id()).append('=').append(e.getValue().getCustomDataPath());
            first = false;
        }
        lines.add(s.toString());
    }

    /** A new scenario: a fresh allocator and service over `cluster` settings. */
    void start(Settings cluster) {
        current = this;
        calls.clear();
        known.clear();
        drawn.clear();
        reroutes = 0;
        ClusterSettings cs = new ClusterSettings(Settings.EMPTY, ClusterSettings.BUILT_IN_CLUSTER_SETTINGS);
        AllocationDeciders deciders = new AllocationDeciders(DeciderRecordings.stock(Settings.EMPTY, cs));
        BalancedShardsAllocator balancer = new BalancedShardsAllocator(Settings.EMPTY, cs);
        try {
            gateway = new Recorded(cs);
        } catch (Exception e) {
            throw new IllegalStateException(e);
        }
        cs.applySettings(cluster);
        service = new AllocationService(deciders, balancer, EmptyClusterInfoService.INSTANCE, () -> SnapshotShardSizeInfo.EMPTY,
            Settings.EMPTY, new ClusterManagerMetrics(NoopMetricsRegistry.INSTANCE));
        Map<String, ExistingShardsAllocator> allocators = new HashMap<>();
        allocators.put("gateway_allocator", new AllocationRecordings.NoopGateway());
        allocators.put(ShardsBatchGatewayAllocator.ALLOCATOR_NAME, gateway);
        service.setExistingShardsAllocators(allocators);
    }

    /** `TimeBasedUUIDGenerator`'s sequence number: the order ids were drawn in. */
    static int sequence(String id) {
        byte[] b = Base64.getUrlDecoder().decode(id);
        return (b[0] & 0xff) | (b[13] & 0xff) << 8 | (b[1] & 0xff) << 16;
    }

    void emit(String name, String op, List<String> args, ClusterState before, ClusterState after, long t0, long t1) throws Exception {
        cases++;
        out.println("case " + name);
        out.println("op " + op);
        for (String a : args) out.println("arg " + a);
        if (before != null) {
            out.println("before " + AllocationRecordings.hex(AllocationRecordings.bytes(before)));
            out.println("after " + AllocationRecordings.hex(AllocationRecordings.bytes(after)));
            out.println("millis " + t0 + " " + t1);
        }
        // Every id drawn, in the order drawn, kept or not.
        for (String id : drawn) out.println("batch " + id);
        drawn.clear();
        for (String id : gateway.ids()) if (!known.contains(id)) throw new IllegalStateException("unseen batch " + id);
        for (String l : lines) out.println(l);
        lines.clear();
        out.println("reroutes " + reroutes);
        reroutes = 0;
        out.println("end");
    }

    ClusterState reroute(String name, ClusterState state) throws Exception {
        ClusterState before = BalancerRecordings.fresh(state);
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = service.reroute(before, "test");
        long t1 = System.currentTimeMillis();
        emit(name, "reroute", List.of(), before, after, t0, t1);
        return after;
    }

    /** Starts every initializing copy; null when none is. */
    ClusterState startAll(String name, ClusterState state) throws Exception {
        ClusterState before = BalancerRecordings.fresh(state);
        List<ShardRouting> init = new RoutingNodes(before, false).shardsWithState(ShardRoutingState.INITIALIZING);
        if (init.isEmpty()) return null;
        List<String> args = new ArrayList<>();
        for (ShardRouting r : init) args.add("started " + r.getIndexName() + " " + r.id() + " " + r.allocationId().getId());
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = service.applyStartedShards(before, init);
        long t1 = System.currentTimeMillis();
        emit(name, "started", args, before, after, t0, t1);
        return after;
    }

    /** Fails the copy of `index`/`shard` on `node`, not marking it stale. */
    ClusterState fail(String name, ClusterState state, String index, int shard, String node) throws Exception {
        ClusterState before = BalancerRecordings.fresh(state);
        ShardRouting copy = null;
        for (ShardRouting r : before.routingTable().index(index).shard(shard).shards()) {
            if (node.equals(r.currentNodeId())) copy = r;
        }
        if (copy == null) throw new IllegalStateException("no copy of " + index + "/" + shard + " on " + node);
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = service.applyFailedShards(before,
            List.of(new org.opensearch.cluster.routing.allocation.FailedShard(copy, "boom", null, false)), List.of());
        long t1 = System.currentTimeMillis();
        emit(name, "failed", List.of("failed " + index + " " + shard + " " + copy.allocationId().getId() + " 0 boom"),
            before, after, t0, t1);
        return after;
    }

    /** What the nodes hold: node, index and shard to the answer. */
    static final class Held {
        final Map<String, GatewayStartedShard> copies = new HashMap<>();
        final Map<String, Exception> failures = new HashMap<>();

        Held copy(String node, String index, int shard, String id, boolean primary) {
            copies.put(node + "/" + index + "/" + shard, new GatewayStartedShard(id, primary, null, null));
            return this;
        }

        Held ahead(String node, String index, int shard, String id, long term, long version) {
            ShardId sid = new ShardId(index, index + "-uuid", shard);
            copies.put(node + "/" + index + "/" + shard, new GatewayStartedShard(id, false,
                new org.opensearch.indices.replication.checkpoint.ReplicationCheckpoint(sid, term, 3, version, "Lucene104"), null));
            return this;
        }

        Held locked(String node, String index, int shard, String id, boolean primary) {
            ShardId sid = new ShardId(index, index + "-uuid", shard);
            copies.put(node + "/" + index + "/" + shard, new GatewayStartedShard(id, primary, null,
                new ShardLockObtainFailedException(sid, "obtaining shard lock timed out")));
            return this;
        }

        Held timeout(String node) {
            failures.put(node, null);
            return this;
        }

        Held fail(String node) {
            failures.put(node, new IllegalStateException("boom"));
            return this;
        }
    }

    /** Answers recorded call `call` with what `held` says each asked node holds. */
    void answer(String name, int call, Held held) throws Exception {
        Listed c = calls.get(call);
        List<NodeGatewayStartedShardsBatch> answers = new ArrayList<>();
        List<FailedNodeException> failures = new ArrayList<>();
        List<String> args = new ArrayList<>();
        args.add("call " + call);
        for (DiscoveryNode node : c.nodes) {
            if (held.failures.containsKey(node.getId())) {
                Exception cause = held.failures.get(node.getId());
                boolean retry = cause == null;
                if (retry) cause = new ReceiveTimeoutTransportException(node, "internal:gateway/local/started_shards_batch[n]", "timed out");
                failures.add(new FailedNodeException(node.getId(), "Failed node [" + node.getId() + "]", cause));
                args.add("failed " + node.getId() + " " + (retry ? 1 : 0));
                continue;
            }
            Map<ShardId, GatewayStartedShard> shards = new LinkedHashMap<>();
            for (ShardId id : c.shards.keySet()) {
                GatewayStartedShard g = held.copies.get(node.getId() + "/" + id.getIndexName() + "/" + id.id());
                shards.put(id, g == null ? new GatewayStartedShard(null, false, null, null) : g);
            }
            NodeGatewayStartedShardsBatch a = new NodeGatewayStartedShardsBatch(node, shards);
            BytesStreamOutput bytes = new BytesStreamOutput();
            bytes.setVersion(Version.V_3_10_0);
            a.writeTo(bytes);
            args.add("node " + AllocationRecordings.hex(BytesReference.toBytes(bytes.bytes())));
            answers.add(a);
        }
        c.listener.onResponse(new NodesGatewayStartedShardsBatch(new ClusterName("rig"), answers, failures));
        emit(name, "answer", args, null, null, 0, 0);
    }

    static AllocationRecordings.Idx stored(String name, int shards, int replicas) throws Exception {
        AllocationRecordings.Idx i = new AllocationRecordings.Idx(name, shards, replicas);
        for (int s = 0; s < shards; s++) {
            i.cx(s, null, true, 'U', null).sync(s, name + "-" + s + "-p").term(s, 2);
            for (int r = 0; r < replicas; r++) i.c(s, null, false, 'U', null);
        }
        return i;
    }

    static ClusterState state(Settings cluster, int nodes, AllocationRecordings.Idx... indices) throws Exception {
        return BalancerRecordings.state(cluster, BalancerRecordings.nodes(nodes), indices);
    }

    void record() throws Exception {
        Settings none = Settings.EMPTY;

        // A restart: every primary waits for all nodes, then goes where its in-sync copy is; replicas follow.
        start(none);
        ClusterState s = state(none, 3, stored("i", 3, 1));
        s = reroute("restart/r0", s);
        s = reroute("restart/r1", s);
        Held restart = new Held();
        for (int k = 0; k < 3; k++) restart.copy("n" + (k % 3 + 1), "i", k, "i-" + k + "-p", true);
        answer("restart/a0", 0, restart);
        s = reroute("restart/r2", s);
        s = startAll("restart/s0", s);
        s = reroute("restart/r3", s);

        // Failed nodes: a timeout is asked again, any other failure is not.
        start(none);
        s = state(none, 3, stored("f", 2, 0));
        s = reroute("failures/r0", s);
        answer("failures/a0", 0, new Held().copy("n1", "f", 0, "f-0-p", true).timeout("n2").fail("n3"));
        s = reroute("failures/r1", s);
        answer("failures/a1", 1, new Held().copy("n2", "f", 1, "f-1-p", true));
        s = reroute("failures/r2", s);

        // No valid copy: a stale id is not one; a copy whose lock timed out still is.
        start(none);
        s = state(none, 2, stored("v", 2, 0));
        s = reroute("valid/r0", s);
        answer("valid/a0", 0, new Held().copy("n1", "v", 0, "old", true).locked("n2", "v", 1, "v-1-p", true));
        s = reroute("valid/r1", s);

        // Several batches, answered out of order.
        Settings two = BalancerRecordings.cluster("cluster.allocator.gateway.batch_size", "2");
        start(two);
        s = state(two, 3, stored("b", 5, 0));
        s = reroute("batches/r0", s);
        Held spread = new Held();
        for (int k = 0; k < 5; k++) spread.copy("n" + (k % 3 + 1), "b", k, "b-" + k + "-p", true);
        answer("batches/a0", 0, spread);
        answer("batches/a1", 2, spread);
        s = reroute("batches/r1", s);
        answer("batches/a2", 1, spread);
        s = reroute("batches/r2", s);

        // The holder is filtered out: the primary is forced there or waits.
        start(none);
        s = state(none, 3, stored("x", 1, 0).set("index.routing.allocation.exclude._name", "n2"));
        s = reroute("excluded/r0", s);
        answer("excluded/a0", 0, new Held().copy("n2", "x", 0, "x-0-p", true));
        s = reroute("excluded/r1", s);

        // A node leaves before its answer is used.
        start(none);
        s = state(none, 3, stored("l", 2, 0));
        s = reroute("left/r0", s);
        s = AllocationRecordings.without(s, "n3");
        answer("left/a0", 0, new Held().copy("n1", "l", 0, "l-0-p", true).copy("n3", "l", 1, "l-1-p", true));
        s = reroute("left/r1", s);

        // Two in-sync copies: one without a store exception that was a primary wins.
        start(none);
        AllocationRecordings.Idx two_copies = new AllocationRecordings.Idx("t", 1, 0);
        two_copies.cx(0, null, true, 'U', null).sync(0, "a", "b").term(0, 3);
        s = state(none, 3, two_copies);
        s = reroute("copies/r0", s);
        answer("copies/a0", 0, new Held().copy("n1", "t", 0, "a", false).copy("n2", "t", 0, "b", true)
            .locked("n3", "t", 0, "a", true));
        s = reroute("copies/r1", s);

        // Copies none of which was a primary: the checkpoint ahead wins, one without any comes last.
        start(none);
        AllocationRecordings.Idx three = new AllocationRecordings.Idx("c", 1, 0);
        three.cx(0, null, true, 'U', null).sync(0, "a", "b", "c").term(0, 3);
        s = state(none, 3, three);
        s = reroute("checkpoints/r0", s);
        answer("checkpoints/a0", 0, new Held().ahead("n1", "c", 0, "a", 2, 5).ahead("n2", "c", 0, "b", 2, 9)
            .copy("n3", "c", 0, "c", false));
        s = reroute("checkpoints/r1", s);

        // One node holds every copy and takes one primary recovery at a time.
        Settings one = BalancerRecordings.cluster("cluster.routing.allocation.node_initial_primaries_recoveries", "1");
        start(one);
        s = state(one, 2, stored("o", 3, 0));
        s = reroute("throttled/r0", s);
        Held all = new Held();
        for (int k = 0; k < 3; k++) all.copy("n1", "o", k, "o-" + k + "-p", true);
        answer("throttled/a0", 0, all);
        s = reroute("throttled/r1", s);
        s = startAll("throttled/s0", s);
        s = reroute("throttled/r2", s);

        // A primary that failed on its node while the new fetch runs goes to the other copy once the data is in.
        start(none);
        AllocationRecordings.Idx twice = new AllocationRecordings.Idx("g", 1, 0);
        twice.cx(0, null, true, 'U', null).sync(0, "a", "b").term(0, 2);
        s = state(none, 3, twice);
        s = reroute("refail/r0", s);
        Held both = new Held().copy("n1", "g", 0, "a", true).copy("n2", "g", 0, "b", false);
        answer("refail/a0", 0, both);
        s = reroute("refail/r1", s);
        s = fail("refail/f0", s, "g", 0, "n1");
        answer("refail/a1", 1, both);
        s = reroute("refail/r2", s);

        // Replicas recovering after a restart wait without a fetch while no node will take them.
        start(none);
        AllocationRecordings.Idx after = new AllocationRecordings.Idx("p", 2, 1);
        for (int k = 0; k < 2; k++) after.cx(k, null, true, 'U', null).cx(k, null, false, 'U', null).sync(k, "p-" + k + "-p", "p-" + k + "-r")
            .term(k, 2);
        s = state(none, 2, after);
        s = reroute("replicas/r0", s);
        answer("replicas/a0", 0, new Held().copy("n1", "p", 0, "p-0-p", true).copy("n2", "p", 1, "p-1-p", true));
        s = reroute("replicas/r1", s);

        // A disabled allocation leaves the found copy unassigned with a no.
        Settings off = BalancerRecordings.cluster("cluster.routing.allocation.enable", "none");
        start(off);
        s = state(off, 2, stored("d", 1, 0));
        s = reroute("disabled/r0", s);
        answer("disabled/a0", 0, new Held().copy("n2", "d", 0, "d-0-p", true));
        s = reroute("disabled/r1", s);
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("gateway.txt"), StandardCharsets.UTF_8))) {
            GatewayRecordings r = new GatewayRecordings(out);
            r.record();
            System.err.println("cases: " + r.cases);
        }
    }
}
