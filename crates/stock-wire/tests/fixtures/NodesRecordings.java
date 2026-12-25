/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for the
 * nodes-level actions every member of a cluster answers: node info, node
 * stats, node usage and hot threads, their per-node requests and responses,
 * at version 3.10.0. Each row is `kind<TAB>description<TAB>hex`. Every
 * message is read back through its StreamInput constructor and written
 * again, and the two must agree.
 *
 * The responses are what a node holding no shards answers: the indices
 * section is the one `IndicesService.stats` builds with no shard, and the
 * values the Rust member reads from its own process are fixed here so the
 * Rust test can write the same.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out NodesRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.admin.cluster.node.stats.NodesRecordings > nodes.txt
 */
package org.opensearch.action.admin.cluster.node.stats;

import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.net.InetAddress;
import java.util.Collections;
import java.util.HashMap;
import java.util.Map;

import org.opensearch.Build;
import org.opensearch.Version;
import org.opensearch.action.admin.cluster.node.hotthreads.NodeHotThreads;
import org.opensearch.action.admin.cluster.node.hotthreads.NodesHotThreadsRequest;
import org.opensearch.action.admin.cluster.node.info.NodeInfo;
import org.opensearch.action.admin.cluster.node.info.NodesInfoRequest;
import org.opensearch.action.admin.cluster.node.info.PluginsAndModules;
import org.opensearch.action.admin.cluster.node.info.TransportNodesInfoAction;
import org.opensearch.action.admin.cluster.node.usage.NodeUsage;
import org.opensearch.action.admin.cluster.node.usage.NodesUsageRequest;
import org.opensearch.action.admin.indices.stats.CommonStats;
import org.opensearch.action.admin.indices.stats.CommonStatsFlags;
import org.opensearch.action.admin.indices.stats.StatusCounterStats;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.transport.BoundTransportAddress;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.indices.breaker.AllCircuitBreakerStats;
import org.opensearch.core.indices.breaker.CircuitBreakerStats;
import org.opensearch.core.tasks.TaskId;
import org.opensearch.http.HttpInfo;
import org.opensearch.indices.NodeIndicesStats;
import org.opensearch.monitor.fs.FsInfo;
import org.opensearch.monitor.os.OsInfo;
import org.opensearch.monitor.os.OsStats;
import org.opensearch.monitor.process.ProcessInfo;
import org.opensearch.monitor.process.ProcessStats;
import org.opensearch.plugins.PluginInfo;
import org.opensearch.script.ScriptStats;
import org.opensearch.threadpool.ThreadPoolInfo;
import org.opensearch.threadpool.ThreadPoolStats;
import org.opensearch.transport.TransportInfo;
import org.opensearch.transport.TransportRequest;
import org.opensearch.transport.TransportStats;

public final class NodesRecordings {
    static final Version V = Version.V_3_10_0;

    interface Reader<T> {
        T read(StreamInput in) throws Exception;
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    static byte[] bytes(Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(V);
        w.writeTo(out);
        return BytesReference.toBytes(out.bytes());
    }

    /** Writes `w`, reads it back with `reader`, writes that, and prints the row when both agree. */
    static <T extends Writeable> void row(String kind, String desc, Writeable w, Reader<T> reader) throws Exception {
        byte[] first = bytes(w);
        StreamInput in = StreamInput.wrap(first);
        in.setVersion(V);
        T back = reader.read(in);
        if (in.available() != 0) throw new IllegalStateException(kind + " " + desc + ": bytes left reading back");
        byte[] second = bytes(back);
        if (!java.util.Arrays.equals(first, second)) throw new IllegalStateException(kind + " " + desc + ": round trip differs");
        System.out.println(kind + "\t" + desc + "\t" + hex(first));
    }

    static TransportAddress address(int port) throws Exception {
        return new TransportAddress(InetAddress.getByAddress(new byte[] { 127, 0, 0, 1 }), port);
    }

    static DiscoveryNode node() throws Exception {
        return new DiscoveryNode(
            "rust-1",
            "cnVzdC1tZW1iZXItMDAwMQ",
            "ZXBoZW1lcmFsLTAwMDAwMQ",
            "127.0.0.1",
            "127.0.0.1",
            address(19310),
            Collections.emptyMap(),
            Collections.emptySet(),
            V
        );
    }

    static void setTaskParent(TransportRequest request) {
        request.setParentTask(new TaskId("bWFuYWdlci0wMDAwMDAwMQ", 42));
    }

    static Object construct(Class<?> c, Object... args) throws Exception {
        for (Constructor<?> k : c.getDeclaredConstructors()) {
            if (k.getParameterCount() == args.length && k.getParameterTypes()[0] != StreamInput.class) {
                k.setAccessible(true);
                return k.newInstance(args);
            }
        }
        throw new IllegalStateException("no constructor of " + c + " with " + args.length + " arguments");
    }

    static void set(Object target, String name, Object value) throws Exception {
        Field f = target.getClass().getDeclaredField(name);
        f.setAccessible(true);
        f.set(target, value);
    }

    // ---- requests ----

    static void requests() throws Exception {
        NodesInfoRequest all = new NodesInfoRequest().all();
        TransportNodesInfoAction.NodeInfoRequest infoAll = new TransportNodesInfoAction.NodeInfoRequest(all);
        setTaskParent(infoAll);
        row("info_request", "all", infoAll, TransportNodesInfoAction.NodeInfoRequest::new);

        NodesInfoRequest cat = new NodesInfoRequest("rust-1").clear().addMetrics("jvm", "os", "process", "http");
        cat.timeout(TimeValue.timeValueSeconds(30));
        row("info_request", "cat_nodes", new TransportNodesInfoAction.NodeInfoRequest(cat), TransportNodesInfoAction.NodeInfoRequest::new);

        NodesInfoRequest ingest = new NodesInfoRequest().clear().addMetric("ingest");
        row("info_request", "ingest", new TransportNodesInfoAction.NodeInfoRequest(ingest), TransportNodesInfoAction.NodeInfoRequest::new);

        NodesStatsRequest statsAll = new NodesStatsRequest().all();
        TransportNodesStatsAction.NodeStatsRequest statsAllNode = new TransportNodesStatsAction.NodeStatsRequest(statsAll);
        setTaskParent(statsAllNode);
        row("stats_request", "all", statsAllNode, TransportNodesStatsAction.NodeStatsRequest::new);

        NodesStatsRequest statsCat = new NodesStatsRequest();
        statsCat.clear().indices(true).addMetrics("jvm", "os", "fs", "process", "script");
        statsCat.indices().setIncludeIndicesStatsByLevel(true);
        row("stats_request", "cat_nodes", new TransportNodesStatsAction.NodeStatsRequest(statsCat), TransportNodesStatsAction.NodeStatsRequest::new);

        NodesStatsRequest statsShards = new NodesStatsRequest();
        statsShards.clear().indices(new CommonStatsFlags(CommonStatsFlags.Flag.Docs, CommonStatsFlags.Flag.Store));
        statsShards.indices().setLevels(new String[] { "shards" });
        statsShards.indices().groups("g1").fieldDataFields("f*").completionDataFields("c*");
        statsShards.indices().setIncludeIndicesStatsByLevel(true);
        statsShards.fileCacheDetailed(true);
        row("stats_request", "shards_level", new TransportNodesStatsAction.NodeStatsRequest(statsShards), TransportNodesStatsAction.NodeStatsRequest::new);

        NodesUsageRequest usage = new NodesUsageRequest().all();
        Class<?> usageNode = Class.forName("org.opensearch.action.admin.cluster.node.usage.TransportNodesUsageAction$NodeUsageRequest");
        row("usage_request", "all", (Writeable) construct(usageNode, usage), in -> (Writeable) usageNode.getConstructor(StreamInput.class).newInstance(in));

        NodesHotThreadsRequest hot = new NodesHotThreadsRequest();
        Class<?> hotNode = Class.forName("org.opensearch.action.admin.cluster.node.hotthreads.TransportNodesHotThreadsAction$NodeRequest");
        row("hot_threads_request", "default", (Writeable) construct(hotNode, hot), in -> (Writeable) hotNode.getConstructor(StreamInput.class).newInstance(in));
    }

    // ---- info ----

    static OsInfo osInfo() {
        return new OsInfo(1000, 4, 4, "Linux", "Ubuntu 24.04 LTS", "amd64", "6.8.0");
    }

    static ProcessInfo processInfo() {
        return new ProcessInfo(4242, false, 1000);
    }

    static TransportInfo transportInfo() throws Exception {
        BoundTransportAddress bound = new BoundTransportAddress(new TransportAddress[] { address(19310) }, address(19310));
        return new TransportInfo(bound, Collections.emptyMap());
    }

    static HttpInfo httpInfo() throws Exception {
        BoundTransportAddress bound = new BoundTransportAddress(new TransportAddress[] { address(19200) }, address(19200));
        return new HttpInfo(bound, 104857600L);
    }

    /** What a Java node with the security plugin answers for `plugins`: two plugins, one extending others, and a module. */
    static PluginsAndModules javaPlugins() {
        PluginInfo security = new PluginInfo(
            "opensearch-security",
            "Provide access control related features for OpenSearch",
            "3.10.0.0",
            V,
            "21",
            "org.opensearch.security.OpenSearchSecurityPlugin",
            null,
            Collections.emptyList(),
            false
        );
        PluginInfo neural = new PluginInfo(
            "opensearch-neural-search",
            "A plugin that adds dense neural retrieval into the OpenSearch ecosytem",
            "3.10.0.0",
            V,
            "21",
            "org.opensearch.neuralsearch.plugin.NeuralSearch",
            "neural-search",
            java.util.List.of("opensearch-knn", "opensearch-ml"),
            false
        );
        PluginInfo netty = new PluginInfo(
            "transport-netty4",
            "Netty 4 based transport implementation",
            "3.10.0",
            V,
            "21",
            "org.opensearch.transport.Netty4Plugin",
            null,
            Collections.emptyList(),
            false
        );
        return new PluginsAndModules(java.util.List.of(neural, security), java.util.List.of(netty));
    }

    static Settings settings() {
        return Settings.builder().put("cluster.name", "oss-stock-rig").put("node.name", "rust-1").build();
    }

    static Build build() {
        return new Build(Build.Type.TAR, "0000000000000000000000000000000000000000", "2026-12-25T00:00:00Z", false, "3.10.0", "oss-stock");
    }

    static void info() throws Exception {
        row("os_info", "linux", osInfo(), OsInfo::new);
        row("process_info", "pid", processInfo(), ProcessInfo::new);
        row("transport_info", "one", transportInfo(), TransportInfo::new);
        row("thread_pool_info", "empty", new ThreadPoolInfo(Collections.emptyList()), ThreadPoolInfo::new);
        row(
            "plugins_info",
            "empty",
            new PluginsAndModules(Collections.emptyList(), Collections.emptyList()),
            PluginsAndModules::new
        );

        row("http_info", "one", httpInfo(), HttpInfo::new);
        row("plugins_info", "security", javaPlugins(), PluginsAndModules::new);
        NodeInfo java = new NodeInfo(V, build(), node(), null, null, null, null, null, null, httpInfo(), javaPlugins(), null, null, null, null);
        row("info_response", "java_http_plugins", java, NodeInfo::new);

        NodeInfo full = new NodeInfo(
            V,
            build(),
            node(),
            settings(),
            osInfo(),
            processInfo(),
            null,
            new ThreadPoolInfo(Collections.emptyList()),
            transportInfo(),
            null,
            new PluginsAndModules(Collections.emptyList(), Collections.emptyList()),
            null,
            null,
            null,
            null
        );
        row("info_response", "member", full, NodeInfo::new);

        NodeInfo bare = new NodeInfo(V, build(), node(), null, null, null, null, null, null, null, null, null, null, null, null);
        row("info_response", "bare", bare, NodeInfo::new);
    }

    // ---- stats ----

    static OsStats osStats() {
        return new OsStats(
            1766620800000L,
            new OsStats.Cpu((short) 7, new double[] { 0.5, 0.25, 0.125 }),
            new OsStats.Mem(16L << 30, 8L << 30),
            new OsStats.Swap(2L << 30, 1L << 30),
            null
        );
    }

    static ProcessStats processStats() {
        return new ProcessStats(1766620800000L, 87, 1048576, new ProcessStats.Cpu((short) 3, 12345), new ProcessStats.Mem(1L << 32));
    }

    static FsInfo fsInfo() throws Exception {
        FsInfo.Path path = new FsInfo.Path("/srv/rust-1", "/ (/dev/sda1)", 100L << 30, 40L << 30, 30L << 30);
        set(path, "type", "ext4");
        return new FsInfo(1766620800000L, null, new FsInfo.Path[] { path });
    }

    static org.opensearch.action.search.SearchRequestStats searchRequestStats() {
        return new org.opensearch.action.search.SearchRequestStats(
            new org.opensearch.common.settings.ClusterSettings(Settings.EMPTY, org.opensearch.common.settings.ClusterSettings.BUILT_IN_CLUSTER_SETTINGS)
        );
    }

    static NodeIndicesStats indices(CommonStatsFlags flags) {
        if (flags.getIncludeIndicesStatsByLevel()) {
            NodeIndicesStats.StatsLevel level = NodeIndicesStats.getAcceptedLevel(flags.getLevels());
            return new NodeIndicesStats(new CommonStats(flags), new HashMap<>(), searchRequestStats(), new StatusCounterStats(), level);
        }
        return new NodeIndicesStats(new CommonStats(flags), new HashMap<>(), searchRequestStats(), new StatusCounterStats());
    }

    static NodeStats stats(NodeIndicesStats indices, boolean rest) throws Exception {
        Object[] args = new Object[35];
        args[0] = node();
        args[1] = 1766620800000L;
        args[2] = indices;
        if (rest) {
            args[3] = osStats();
            args[4] = processStats();
            args[6] = new ThreadPoolStats(Collections.emptyList());
            args[7] = fsInfo();
            args[8] = new TransportStats(13, 13, 100, 20000, 90, 15000);
            args[10] = new AllCircuitBreakerStats(new CircuitBreakerStats[0]);
            args[11] = new ScriptStats(0, 0, 0);
        }
        args[34] = 0L;
        return (NodeStats) construct(NodeStats.class, args);
    }

    static void stats() throws Exception {
        row("os_stats", "linux", osStats(), OsStats::new);
        row("process_stats", "self", processStats(), ProcessStats::new);
        row("fs_stats", "one_path", fsInfo(), FsInfo::new);
        row("transport_stats", "counts", new TransportStats(13, 13, 100, 20000, 90, 15000), TransportStats::new);
        row("thread_pool_stats", "empty", new ThreadPoolStats(Collections.emptyList()), ThreadPoolStats::new);
        row("breaker_stats", "empty", new AllCircuitBreakerStats(new CircuitBreakerStats[0]), AllCircuitBreakerStats::new);
        row("script_stats", "zero", new ScriptStats(0, 0, 0), ScriptStats::new);

        for (CommonStatsFlags.Flag flag : CommonStatsFlags.Flag.values()) {
            row("common_stats", flag.name(), new CommonStats(new CommonStatsFlags(flag)), CommonStats::new);
        }
        row("common_stats", "ALL", new CommonStats(CommonStatsFlags.ALL), CommonStats::new);

        CommonStatsFlags plain = new CommonStatsFlags().all();
        row("indices_stats", "all_unleveled", indices(plain), NodeIndicesStats::new);
        CommonStatsFlags node = new CommonStatsFlags().all();
        node.setIncludeIndicesStatsByLevel(true);
        row("indices_stats", "all_node", indices(node), NodeIndicesStats::new);
        CommonStatsFlags byIndex = new CommonStatsFlags(CommonStatsFlags.Flag.Docs);
        byIndex.setIncludeIndicesStatsByLevel(true);
        byIndex.setLevels(new String[] { "indices" });
        row("indices_stats", "docs_indices", indices(byIndex), NodeIndicesStats::new);
        CommonStatsFlags byShard = new CommonStatsFlags(CommonStatsFlags.Flag.Docs);
        byShard.setIncludeIndicesStatsByLevel(true);
        byShard.setLevels(new String[] { "shards" });
        row("indices_stats", "docs_shards", indices(byShard), NodeIndicesStats::new);

        row("stats_response", "bare", stats(null, false), NodeStats::new);
        row("stats_response", "member_cat", stats(indices(node), true), NodeStats::new);
    }

    // ---- usage and hot threads ----

    static void usage() throws Exception {
        Map<String, Long> rest = new HashMap<>();
        Map<String, Object> aggs = new HashMap<>();
        row("usage_response", "empty", new NodeUsage(node(), 1766620800000L, 1766610000000L, rest, aggs), NodeUsage::new);
        row("usage_response", "null", new NodeUsage(node(), 1766620800000L, 1766610000000L, null, null), NodeUsage::new);
        row("hot_threads_response", "text", new NodeHotThreads(node(), "::: {rust-1}\n   no hot threads\n"), in -> {
            Constructor<NodeHotThreads> k = NodeHotThreads.class.getDeclaredConstructor(StreamInput.class);
            k.setAccessible(true);
            return k.newInstance(in);
        });
    }

    public static void main(String[] args) throws Exception {
        requests();
        info();
        stats();
        usage();
    }
}
