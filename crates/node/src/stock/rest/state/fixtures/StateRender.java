package fixture;

import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.HashMap;
import java.util.Map;

import org.opensearch.Version;
import org.opensearch.action.support.IndicesOptions;
import org.opensearch.cluster.ClusterModule;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.metadata.IndexNameExpressionResolver;
import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.cluster.routing.RoutingTable;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.util.concurrent.ThreadContext;
import org.opensearch.common.xcontent.XContentFactory;
import org.opensearch.core.common.io.stream.NamedWriteableAwareStreamInput;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.xcontent.ToXContent;
import org.opensearch.core.xcontent.XContentBuilder;

/**
 * Renders a recorded cluster state as RestClusterStateAction answers
 * GET _cluster/state/{metric}/{indices}: TransportClusterStateAction's
 * buildResponse filter, then the REST body. Args: the directory of
 * state-{v}.bin files, a cases file of "version TAB metric TAB indices"
 * lines ("_all" for no indices), and the output file, which gets each case
 * line followed by TAB and the JSON body.
 */
public final class StateRender {
    public static void main(String[] args) throws Exception {
        org.opensearch.OpenSearchServerException.registerExceptions();
        StringBuilder all = new StringBuilder();
        for (String line : Files.readAllLines(Paths.get(args[1]))) {
            if (line.isEmpty() || line.startsWith("#")) {
                continue;
            }
            String[] c = line.split("\t");
            all.append(line).append('\t').append(render(Paths.get(args[0], "state-" + c[0] + ".bin"), c[1], c[2])).append('\n');
        }
        Files.write(Paths.get(args[2]), all.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8));
    }

    static String render(java.nio.file.Path path, String metric, String indexList) throws Exception {
        byte[] bytes = Files.readAllBytes(path);
        java.util.List<NamedWriteableRegistry.Entry> entries = new java.util.ArrayList<>(ClusterModule.getNamedWriteables());
        entries.addAll(new org.opensearch.indices.IndicesModule(java.util.Collections.emptyList()).getNamedWriteables());
        NamedWriteableRegistry registry = new NamedWriteableRegistry(entries);
        StreamInput in = new NamedWriteableAwareStreamInput(StreamInput.wrap(bytes), registry);
        in.setVersion(Version.CURRENT);
        ClusterState current = ClusterState.readFrom(in, null);

                java.util.EnumSet<ClusterState.Metric> metrics = ClusterState.Metric.parseString(metric, true);
        boolean nodes = metrics.contains(ClusterState.Metric.NODES)
            || metrics.contains(ClusterState.Metric.MASTER_NODE)
            || metrics.contains(ClusterState.Metric.CLUSTER_MANAGER_NODE);
        boolean routing = metrics.contains(ClusterState.Metric.ROUTING_TABLE)
            || metrics.contains(ClusterState.Metric.ROUTING_NODES);
        String[] indices = indexList.equals("_all") ? new String[0] : indexList.split(",");

        ClusterState.Builder builder = ClusterState.builder(current.getClusterName());
        builder.version(current.version());
        builder.stateUUID(current.stateUUID());
        if (nodes) {
            builder.nodes(current.nodes());
        }
        if (routing) {
            if (indices.length > 0) {
                RoutingTable.Builder table = RoutingTable.builder();
                String[] names = new IndexNameExpressionResolver(new ThreadContext(Settings.EMPTY))
                    .concreteIndexNames(current, IndicesOptions.lenientExpandOpen(), indices);
                for (String name : names) {
                    if (current.routingTable().getIndicesRouting().containsKey(name)) {
                        table.add(current.routingTable().getIndicesRouting().get(name));
                    }
                }
                builder.routingTable(table.build());
            } else {
                builder.routingTable(current.routingTable());
            }
        }
        if (metrics.contains(ClusterState.Metric.BLOCKS)) {
            builder.blocks(current.blocks());
        }
        Metadata.Builder md = Metadata.builder();
        md.clusterUUID(current.metadata().clusterUUID());
        md.coordinationMetadata(current.coordinationMetadata());
        builder.metadata(md);
        ClusterState state = builder.build();

        XContentBuilder out = XContentFactory.jsonBuilder();
        out.startObject();
        out.field("cluster_name", state.getClusterName().value());
        Map<String, String> params = new HashMap<>();
        params.put("metric", metric);
        params.put(Metadata.CONTEXT_MODE_PARAM, Metadata.CONTEXT_MODE_API);
        state.toXContent(out, new ToXContent.MapParams(params));
        out.endObject();
        return org.opensearch.core.common.bytes.BytesReference.bytes(out).utf8ToString();
    }
}
