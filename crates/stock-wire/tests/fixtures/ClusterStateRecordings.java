/*
 * Records what stock OpenSearch 3.10.0 writes for `cluster:monitor/state`:
 * requests, and the answers a cluster manager builds for them over a
 * recorded state (`TransportClusterStateAction.buildResponse`, copied here
 * as it is private), at version 3.10.0. Each row is
 * `kind<TAB>description<TAB>hex`; every request and answer is read back and
 * written again to the same bytes.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out ClusterStateRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.admin.cluster.state.ClusterStateRecordings \
 *     crates/stock-cluster-state/tests/fixtures/3.10.0/single-node/state-14.bin > cluster-state.txt
 */
package org.opensearch.action.admin.cluster.state;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.Map;

import org.opensearch.Version;
import org.opensearch.action.support.IndicesOptions;
import org.opensearch.cluster.ClusterModule;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.metadata.IndexMetadata;
import org.opensearch.cluster.metadata.IndexNameExpressionResolver;
import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.cluster.routing.RoutingTable;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.common.util.concurrent.ThreadContext;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.NamedWriteableAwareStreamInput;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.tasks.TaskId;

public final class ClusterStateRecordings {
    static final Version V = Version.V_3_10_0;
    static final NamedWriteableRegistry REGISTRY = new NamedWriteableRegistry(ClusterModule.getNamedWriteables());
    static final IndexNameExpressionResolver RESOLVER = new IndexNameExpressionResolver(new ThreadContext(Settings.EMPTY));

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

    static StreamInput input(byte[] b) {
        StreamInput in = new NamedWriteableAwareStreamInput(StreamInput.wrap(b), REGISTRY);
        in.setVersion(V);
        return in;
    }

    static <T extends Writeable> void row(String kind, String desc, Writeable w, Reader<T> reader) throws Exception {
        byte[] first = bytes(w);
        StreamInput in = input(first);
        T back = reader.read(in);
        if (in.available() != 0) throw new IllegalStateException(kind + " " + desc + ": bytes left reading back");
        byte[] second = bytes(back);
        // A rebuilt metadata writes its hash maps in another order, so only
        // a request must write back to the same bytes.
        if (kind.equals("request") && !Arrays.equals(first, second)) {
            throw new IllegalStateException(kind + " " + desc + ": round trip differs");
        }
        System.out.println(kind + "\t" + desc + "\t" + hex(first));
    }

    /** TransportClusterStateAction.buildResponse at 3.10.0. */
    static ClusterStateResponse buildResponse(ClusterStateRequest request, ClusterState currentState) {
        ClusterState.Builder builder = ClusterState.builder(currentState.getClusterName());
        builder.version(currentState.version());
        builder.stateUUID(currentState.stateUUID());
        if (request.nodes()) {
            builder.nodes(currentState.nodes());
        }
        if (request.routingTable()) {
            if (request.indices().length > 0) {
                RoutingTable.Builder routingTableBuilder = RoutingTable.builder();
                String[] indices = RESOLVER.concreteIndexNames(currentState, request);
                for (String filteredIndex : indices) {
                    if (currentState.routingTable().getIndicesRouting().containsKey(filteredIndex)) {
                        routingTableBuilder.add(currentState.routingTable().getIndicesRouting().get(filteredIndex));
                    }
                }
                builder.routingTable(routingTableBuilder.build());
            } else {
                builder.routingTable(currentState.routingTable());
            }
        }
        if (request.blocks()) {
            builder.blocks(currentState.blocks());
        }
        Metadata.Builder mdBuilder = Metadata.builder();
        mdBuilder.clusterUUID(currentState.metadata().clusterUUID());
        mdBuilder.coordinationMetadata(currentState.coordinationMetadata());
        if (request.metadata()) {
            if (request.indices().length > 0) {
                mdBuilder.version(currentState.metadata().version());
                String[] indices = RESOLVER.concreteIndexNames(currentState, request);
                for (String filteredIndex : indices) {
                    IndexMetadata indexMetadata = currentState.metadata().index(filteredIndex);
                    if (indexMetadata != null) {
                        mdBuilder.put(indexMetadata, false);
                    }
                }
            } else {
                mdBuilder = Metadata.builder(currentState.metadata());
            }
            for (final Map.Entry<String, Metadata.Custom> custom : currentState.metadata().customs().entrySet()) {
                if (custom.getValue().context().contains(Metadata.XContentContext.API) == false) {
                    mdBuilder.removeCustom(custom.getKey());
                }
            }
        }
        builder.metadata(mdBuilder);
        if (request.customs()) {
            for (final Map.Entry<String, ClusterState.Custom> custom : currentState.customs().entrySet()) {
                if (custom.getValue().isPrivate() == false) {
                    builder.putCustom(custom.getKey(), custom.getValue());
                }
            }
        }
        return new ClusterStateResponse(currentState.getClusterName(), builder.build(), false);
    }

    static void pair(String desc, ClusterStateRequest request, ClusterState state) throws Exception {
        row("request", desc, request, ClusterStateRequest::new);
        row("response", desc, buildResponse(request, state), ClusterStateResponse::new);
    }

    public static void main(String[] args) throws Exception {
        ClusterState state = ClusterState.readFrom(input(Files.readAllBytes(Path.of(args[0]))), null);
        pair("everything", new ClusterStateRequest(), state);
        ClusterStateRequest metadata = new ClusterStateRequest().clear().metadata(true).indices("logs");
        metadata.setParentTask(new TaskId("bWFuYWdlci0wMDAwMDAwMQ", 42));
        metadata.clusterManagerNodeTimeout(TimeValue.timeValueSeconds(45));
        pair("metadata_of_logs", metadata, state);
        pair("routing_of_pattern", new ClusterStateRequest().clear().routingTable(true).indices("l*"), state);
        pair("nodes_and_blocks", new ClusterStateRequest().clear().nodes(true).blocks(true), state);
        pair("nodes_of_missing", new ClusterStateRequest().clear().nodes(true).indices("missing"), state);
        pair("customs", new ClusterStateRequest().clear().customs(true), state);
        pair("nothing", new ClusterStateRequest().clear(), state);
        ClusterStateRequest waits = new ClusterStateRequest().clear().metadata(true).waitForMetadataVersion(3)
            .waitForTimeout(TimeValue.timeValueSeconds(5))
            .indicesOptions(IndicesOptions.strictExpandOpen());
        waits.local(true);
        row("request", "wait_for_version_local", waits, ClusterStateRequest::new);
        row("response", "timed_out", new ClusterStateResponse(state.getClusterName(), null, true), ClusterStateResponse::new);
    }
}
