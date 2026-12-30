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
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadata;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadataBatch;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataBatch.NodesStoreFilesMetadataBatch;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataHelper.StoreFilesMetadata;
import org.opensearch.index.seqno.RetentionLease;
import org.opensearch.index.store.Store;
import org.opensearch.index.store.StoreFileMetadata;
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
        ActionListener<NodesStoreFilesMetadataBatch> stores;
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
            current.listed("store", shards, nodes, null).stores = l;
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

    Listed listed(String kind, Map<ShardId, ShardAttributes> shards, DiscoveryNode[] nodes,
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
        return c;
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
        final Map<String, StoreFilesMetadata> stores = new HashMap<>();

        /**
         * A store: `files` as name:length:checksum, comma separated; `leases` as node=retained; `sync` the
         * commit's sync id or null.
         */
        Held store(String node, String index, int shard, String files, String leases, String sync) {
            ShardId sid = new ShardId(index, index + "-uuid", shard);
            Map<String, StoreFileMetadata> metadata = new LinkedHashMap<>();
            for (String f : files.isEmpty() ? new String[0] : files.split(",")) {
                String[] p = f.split(":");
                metadata.put(p[0], new StoreFileMetadata(p[0], Long.parseLong(p[1]), p[2], org.apache.lucene.util.Version.LATEST,
                    new org.apache.lucene.util.BytesRef(p[2])));
            }
            Map<String, String> user = new HashMap<>();
            if (sync != null) user.put("sync_id", sync);
            List<RetentionLease> kept = new ArrayList<>();
            for (String l : leases.isEmpty() ? new String[0] : leases.split(",")) {
                String[] p = l.split("=");
                kept.add(new RetentionLease("peer_recovery/" + p[0], Long.parseLong(p[1]), 1, "peer recovery"));
            }
            stores.put(node + "/" + index + "/" + shard, new StoreFilesMetadata(sid, new Store.MetadataSnapshot(metadata, user, 0), kept));
            return this;
        }

        final Map<String, Exception> broken = new HashMap<>();

        /** A store that could not be listed: no files, its leases kept, and the failure. */
        Held broken(String node, String index, int shard, String leases) {
            store(node, index, shard, "", leases, null);
            broken.put(node + "/" + index + "/" + shard, new java.io.IOException("unreadable"));
            return this;
        }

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
        if (c.stores != null) {
            answerStores(name, call, c, held);
            return;
        }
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

    /** Answers a store call: each asked node's store of each shard, empty where `held` has none. */
    void answerStores(String name, int call, Listed c, Held held) throws Exception {
        List<NodeStoreFilesMetadataBatch> answers = new ArrayList<>();
        List<FailedNodeException> failures = new ArrayList<>();
        List<String> args = new ArrayList<>();
        args.add("call " + call);
        for (DiscoveryNode node : c.nodes) {
            if (held.failures.containsKey(node.getId())) {
                Exception cause = held.failures.get(node.getId());
                boolean retry = cause == null;
                if (retry) cause = new ReceiveTimeoutTransportException(node, "internal:cluster/nodes/indices/shard/store/batch[n]",
                    "timed out");
                failures.add(new FailedNodeException(node.getId(), "Failed node [" + node.getId() + "]", cause));
                args.add("failed " + node.getId() + " " + (retry ? 1 : 0));
                continue;
            }
            Map<ShardId, NodeStoreFilesMetadata> shards = new LinkedHashMap<>();
            for (ShardId id : c.shards.keySet()) {
                StoreFilesMetadata m = held.stores.get(node.getId() + "/" + id.getIndexName() + "/" + id.id());
                if (m == null) m = new StoreFilesMetadata(id, Store.MetadataSnapshot.EMPTY, List.of());
                shards.put(id, new NodeStoreFilesMetadata(m, held.broken.get(node.getId() + "/" + id.getIndexName() + "/" + id.id())));
            }
            NodeStoreFilesMetadataBatch a = new NodeStoreFilesMetadataBatch(node, shards);
            BytesStreamOutput bytes = new BytesStreamOutput();
            bytes.setVersion(Version.V_3_10_0);
            a.writeTo(bytes);
            args.add("store " + AllocationRecordings.hex(BytesReference.toBytes(bytes.bytes())));
            answers.add(a);
        }
        c.stores.onResponse(new NodesStoreFilesMetadataBatch(new ClusterName("rig"), answers, failures));
        emit(name, "answer", args, null, null, 0, 0);
    }

    /** Takes nodes out and fails their copies, without a reroute. */
    ClusterState dead(String name, ClusterState state, String... gone) throws Exception {
        ClusterState before = BalancerRecordings.fresh(AllocationRecordings.without(state, gone));
        RandomizedContext.reseed(SEED);
        long t0 = System.currentTimeMillis();
        ClusterState after = service.disassociateDeadNodes(before, false, "test");
        long t1 = System.currentTimeMillis();
        emit(name, "dead", List.of(), before, after, t0, t1);
        return after;
    }

    /** A started primary on n1 and a started replica on `replica` of a one-shard index. */
    static AllocationRecordings.Idx pair(String name, String replica) throws Exception {
        AllocationRecordings.Idx i = new AllocationRecordings.Idx(name, 1, 1);
        i.cx(0, "n1", true, 'S', name + "-p").cx(0, replica, false, 'S', name + "-r").sync(0, name + "-p", name + "-r").term(0, 2);
        return i;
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

        // Forcing: with one holder refused and the other throttled, the primary waits throttled rather than
        // being forced onto the refused one; with its only holder refused and throttled, forcing throttles too.
        Settings slow = BalancerRecordings.cluster("cluster.routing.allocation.node_initial_primaries_recoveries", "1");
        for (String name : new String[] { "forced", "forced_throttled" }) {
            start(slow);
            AllocationRecordings.Idx q = new AllocationRecordings.Idx("q", 1, 0);
            q.cx(0, null, true, 'U', null).sync(0, "a", "b").term(0, 2).set("index.routing.allocation.exclude._name", "n1");
            String busyNode = name.equals("forced") ? "n2" : "n1";
            AllocationRecordings.Idx busy = new AllocationRecordings.Idx("busy", 1, 0);
            busy.c(0, busyNode, true, 'I', "busy-0").sync(0, "busy-0").term(0, 1);
            s = state(slow, 3, q, busy);
            s = reroute(name + "/r0", s);
            Held holders = new Held().copy("n1", "q", 0, "a", true);
            if (name.equals("forced")) holders.copy("n2", "q", 0, "b", true);
            answer(name + "/a0", 0, holders);
            s = reroute(name + "/r1", s);
        }

        // A primary that failed as often as its index allows stays unassigned with a no, forced or not.
        start(none);
        s = state(none, 2, stored("r", 1, 0).set("index.allocation.max_retries", "1"));
        s = reroute("retries/r0", s);
        Held only = new Held().copy("n1", "r", 0, "r-0-p", true);
        answer("retries/a0", 0, only);
        s = reroute("retries/r1", s);
        s = fail("retries/f0", s, "r", 0, "n1");
        answer("retries/a1", 1, only);
        s = reroute("retries/r2", s);
    }

    void recordReplicas() throws Exception {
        Settings none = Settings.EMPTY;
        String now = "index.unassigned.node_left.delayed_timeout";

        // A replica whose node left goes to the node that can recover with no copying, before one with more bytes alike.
        start(none);
        ClusterState s = state(none, 4, pair("m", "n3").set(now, "0"));
        s = dead("matching/d0", s, "n3");
        s = reroute("matching/r0", s);
        answer("matching/a0", 0, new Held().store("n1", "m", 0, "a:100:x,b:50:y", "n1=10,n2=10", null)
            .store("n2", "m", 0, "a:100:x", "", null).store("n4", "m", 0, "a:100:x,b:50:y", "", null));
        s = reroute("matching/r1", s);

        // A matching sync id is a no-op recovery too; a file alike in name only counts nothing.
        start(none);
        s = state(none, 4, pair("y", "n3").set(now, "0"));
        s = dead("syncid/d0", s, "n3");
        s = reroute("syncid/r0", s);
        answer("syncid/a0", 0, new Held().store("n1", "y", 0, "a:100:x,b:50:y", "", "s1")
            .store("n2", "y", 0, "a:100:z", "", "s1").store("n4", "y", 0, "a:100:x", "", "s2"));
        s = reroute("syncid/r1", s);

        // Bytes alike decide without a lease or sync id: a file of the same name and other checksum counts nothing.
        start(none);
        s = state(none, 4, pair("e", "n3").set(now, "0"));
        s = dead("bytes/d0", s, "n3");
        s = reroute("bytes/r0", s);
        answer("bytes/a0", 0, new Held().store("n1", "e", 0, "a:100:x,b:50:y", "", null)
            .store("n2", "e", 0, "a:100:z", "", null).store("n4", "e", 0, "b:50:y", "", null));
        s = reroute("bytes/r1", s);

        // Equal matches: the first in the map of matching nodes wins.
        start(none);
        s = state(none, 5, pair("h", "n3").set(now, "0"));
        s = dead("tie/d0", s, "n3");
        s = reroute("tie/r0", s);
        answer("tie/a0", 0, new Held().store("n1", "h", 0, "a:100:x", "", null).store("n2", "h", 0, "a:100:x", "", null)
            .store("n4", "h", 0, "a:100:x", "", null).store("n5", "h", 0, "a:100:x", "", null));
        s = reroute("tie/r1", s);

        // Two replicas of one shard: the batch holds one, the other is decided with the same data, the first node taken.
        start(none);
        AllocationRecordings.Idx two = new AllocationRecordings.Idx("k", 1, 2);
        two.cx(0, "n1", true, 'S', "k-p").cx(0, "n3", false, 'S', "k-r").cx(0, "n4", false, 'S', "k-s")
            .sync(0, "k-p", "k-r", "k-s").term(0, 2).set(now, "0");
        s = state(none, 5, two);
        s = dead("twice/d0", s, "n3", "n4");
        s = reroute("twice/r0", s);
        answer("twice/a0", 0, new Held().store("n1", "k", 0, "a:100:x,b:50:y", "n1=10,n2=10", null)
            .store("n2", "k", 0, "a:100:x", "", null).store("n5", "k", 0, "b:50:y", "", null));
        s = reroute("twice/r1", s);

        // A primary whose store could not be listed still lends its leases; one that answered empty has no matches.
        start(none);
        s = state(none, 4, pair("v", "n3").set(now, "0"), pair("o", "n3"));
        s = dead("broken/d0", s, "n3");
        s = reroute("broken/r0", s);
        answer("broken/a0", 0, new Held().broken("n1", "v", 0, "n1=10,n4=10").store("n4", "v", 0, "a:100:x", "", null)
            .store("n2", "o", 0, "a:100:x", "", null));
        s = reroute("broken/r1", s);

        // A delayed replica with stores that match nothing is left to the balancer.
        start(none);
        s = state(none, 3, pair("x", "n3"));
        s = dead("unmatched/d0", s, "n3");
        s = reroute("unmatched/r0", s);
        answer("unmatched/a0", 0, new Held().store("n1", "x", 0, "a:100:x", "", null).store("n2", "x", 0, "a:100:z", "", null));
        s = reroute("unmatched/r1", s);

        // A copying recovery whose node can recover by operations is not cancelled for a no-op match.
        start(none);
        s = state(none, 4, pair("g", "n3").set(now, "0"));
        s = dead("kept/d0", s, "n3");
        s = reroute("kept/r0", s);
        answer("kept/a0", 0, new Held().store("n1", "g", 0, "a:100:x,b:50:y", "n1=10", null)
            .store("n4", "g", 0, "a:100:x,b:50:y", "", null));
        s = reroute("kept/r1", s);
        s = reroute("kept/r2", s);
        s = BalancerRecordings.withNodes(s, List.of(AllocationRecordings.node("n5", 15, false)));
        s = reroute("kept/r3", s);
        answer("kept/a1", 1, new Held().store("n1", "g", 0, "a:100:x,b:50:y", "n1=10,n4=3,n5=12", null)
            .store("n5", "g", 0, "a:100:x", "", null));
        s = reroute("kept/r4", s);

        // One incoming recovery a node: the second replica whose best match is taken waits, though another node is free;
        // with no other node, it waits without looking at the stores again.
        Settings incoming = BalancerRecordings.cluster("cluster.routing.allocation.node_concurrent_incoming_recoveries", "1");
        for (int nodes : new int[] { 4, 3 }) {
            String name = nodes == 4 ? "throttled" : "crowded";
            start(incoming);
            s = state(incoming, nodes, pair("t", "n3").set(now, "0"), pair("q", "n3").set(now, "0"));
            s = dead(name + "/d0", s, "n3");
            s = reroute(name + "/r0", s);
            answer(name + "/a0", 0, new Held().store("n1", "t", 0, "a:100:x", "n1=10,n2=10", null)
                .store("n1", "q", 0, "a:100:x", "n1=10,n2=10", null).store("n2", "t", 0, "a:100:x", "", null)
                .store("n2", "q", 0, "a:100:x", "", null));
            s = reroute(name + "/r1", s);
        }

        // With no copy anywhere, a replica whose node left waits for it; a primary that cannot be listed leaves it.
        start(none);
        s = state(none, 3, pair("w", "n3"));
        s = dead("delayed/d0", s, "n3");
        s = reroute("delayed/r0", s);
        answer("delayed/a0", 0, new Held().store("n1", "w", 0, "a:100:x", "n1=10", null));
        s = reroute("delayed/r1", s);
        start(none);
        s = state(none, 3, pair("u", "n3"));
        s = dead("unlisted/d0", s, "n3");
        s = reroute("unlisted/r0", s);
        answer("unlisted/a0", 0, new Held().fail("n1").store("n2", "u", 0, "a:100:x", "", null));
        s = reroute("unlisted/r1", s);

        // A recovery copying files is cancelled once a new node could recover with none, and the replica goes there; the
        // nodes it failed on stay with it and are not a better match. A batch copy not yet seen initialising does not fetch.
        start(none);
        s = state(none, 4, pair("c", "n3").set(now, "0"));
        s = dead("cancel/d0", s, "n3");
        s = reroute("cancel/r0", s);
        Held copying = new Held().store("n1", "c", 0, "a:100:x,b:50:y", "n1=10", null).store("n4", "c", 0, "a:100:x,b:50:y", "", null);
        answer("cancel/a0", 0, copying);
        s = reroute("cancel/r1", s);
        s = fail("cancel/f0", s, "c", 0, "n4");
        answer("cancel/a1", 1, copying);
        s = reroute("cancel/r2", s);
        s = BalancerRecordings.withNodes(s, List.of(AllocationRecordings.node("n5", 15, false)));
        s = reroute("cancel/r3", s);
        s = reroute("cancel/r4", s);
        answer("cancel/a2", 2, new Held().store("n1", "c", 0, "a:100:x,b:50:y", "n1=10,n4=12,n5=11", null)
            .store("n5", "c", 0, "a:100:x", "", null));
        s = reroute("cancel/r5", s);
        s = startAll("cancel/s0", s);
        s = reroute("cancel/r6", s);

        // A replica whose only other node holds its primary goes nowhere; one whose only free node is busy
        // recovering waits throttled. Neither asks for the stores.
        start(none);
        s = state(none, 2, pair("z", "n2").set(now, "0"));
        s = dead("nowhere/d0", s, "n2");
        s = reroute("nowhere/r0", s);
        Settings one = BalancerRecordings.cluster("cluster.routing.allocation.node_concurrent_incoming_recoveries", "1");
        start(one);
        AllocationRecordings.Idx busy = new AllocationRecordings.Idx("busy", 1, 1);
        busy.c(0, "n1", true, 'S', "busy-p").c(0, "n2", false, 'I', "busy-r").sync(0, "busy-p").term(0, 1);
        s = state(one, 3, pair("z", "n3").set(now, "0"), busy);
        s = dead("busy/d0", s, "n3");
        s = reroute("busy/r0", s);

        // As cancel, with a lease the primary keeps for the empty node now recovering: no store, so it is still
        // cancelled.
        start(none);
        s = state(none, 4, pair("c", "n3").set(now, "0"));
        s = dead("leased/d0", s, "n3");
        s = reroute("leased/r0", s);
        answer("leased/a0", 0, copying);
        s = reroute("leased/r1", s);
        s = fail("leased/f0", s, "c", 0, "n4");
        answer("leased/a1", 1, copying);
        s = reroute("leased/r2", s);
        s = BalancerRecordings.withNodes(s, List.of(AllocationRecordings.node("n5", 15, false)));
        s = reroute("leased/r3", s);
        s = reroute("leased/r4", s);
        answer("leased/a2", 2, new Held().store("n1", "c", 0, "a:100:x,b:50:y", "n1=10,n2=5,n4=12,n5=11", null)
            .store("n5", "c", 0, "a:100:x", "", null));
        s = reroute("leased/r5", s);

        // A started replica of a shard whose other replica is cancelled for a no-op node stays where it is.
        start(none);
        AllocationRecordings.Idx three = new AllocationRecordings.Idx("j", 1, 2);
        three.cx(0, "n1", true, 'S', "j-p").cx(0, "n3", false, 'S', "j-r").cx(0, "n2", false, 'S', "j-s")
            .sync(0, "j-p", "j-r", "j-s").term(0, 2).set(now, "0");
        s = state(none, 4, three);
        s = dead("sibling/d0", s, "n3");
        s = reroute("sibling/r0", s);
        answer("sibling/a0", 0, new Held().store("n1", "j", 0, "a:100:x,b:50:y", "n1=10", null)
            .store("n4", "j", 0, "a:100:x,b:50:y", "", null));
        s = reroute("sibling/r1", s);
        s = reroute("sibling/r2", s);
        s = BalancerRecordings.withNodes(s, List.of(AllocationRecordings.node("n5", 15, false)));
        s = reroute("sibling/r3", s);
        answer("sibling/a1", 1, new Held().store("n1", "j", 0, "a:100:x,b:50:y", "n1=10,n5=12", null)
            .store("n5", "j", 0, "a:100:x", "", null));
        s = reroute("sibling/r4", s);

        // As kept, beside a primary found nowhere: the joining node is asked for it in the same round that
        // looks again for a better home for the recovering replica, the replica's stores asked after it.
        start(none);
        s = state(none, 4, pair("g", "n3").set(now, "0"), stored("s", 1, 0));
        s = dead("pending/d0", s, "n3");
        s = reroute("pending/r0", s);
        Held first = new Held().store("n1", "g", 0, "a:100:x,b:50:y", "n1=10", null)
            .store("n4", "g", 0, "a:100:x,b:50:y", "", null);
        for (int k = 0; k < calls.size(); k++) answer("pending/a0" + k, k, first);
        s = reroute("pending/r1", s);
        s = reroute("pending/r2", s);
        s = BalancerRecordings.withNodes(s, List.of(AllocationRecordings.node("n5", 15, false)));
        int asked = calls.size();
        s = reroute("pending/r3", s);
        Held later = new Held().store("n1", "g", 0, "a:100:x,b:50:y", "n1=10,n4=3,n5=12", null)
            .store("n5", "g", 0, "a:100:x", "", null);
        for (int k = asked; k < calls.size(); k++) answer("pending/a1" + k, k, later);
        s = reroute("pending/r4", s);

        // Two batches of one replica each, one answered: the answered one is placed whichever batch comes first.
        Settings single = BalancerRecordings.cluster("cluster.allocator.gateway.batch_size", "1");
        for (int k = 0; k < 2; k++) {
            start(single);
            s = state(single, 4, pair("a", "n3").set(now, "0"), pair("b", "n3").set(now, "0"));
            s = dead("half" + k + "/d0", s, "n3");
            s = reroute("half" + k + "/r0", s);
            answer("half" + k + "/a0", k, new Held().store("n1", "a", 0, "a:100:x", "n1=10,n2=10", null)
                .store("n1", "b", 0, "a:100:x", "n1=10,n2=10", null).store("n2", "a", 0, "a:100:x", "", null)
                .store("n2", "b", 0, "a:100:x", "", null));
            s = reroute("half" + k + "/r1", s);
        }
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(dir.resolve("gateway.txt"), StandardCharsets.UTF_8))) {
            GatewayRecordings r = new GatewayRecordings(out);
            r.record();
            r.recordReplicas();
            System.err.println("cases: " + r.cases);
        }
    }
}
