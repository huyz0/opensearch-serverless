/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for a
 * shard copy's lifecycle: the shard started and shard failed reports a data
 * node sends the cluster manager, and the gateway allocator's per-node
 * fetches (started shards and shard store listings, one-shard and batch
 * forms) with their answers, at version 3.10.0. Each row is
 * `kind<TAB>description<TAB>hex`. Every message is read back through its
 * StreamInput constructor and written again, and the two must agree.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out ShardLifecycleRecordings.java
 *   java -cp "$CP:out" org.opensearch.cluster.action.shard.ShardLifecycleRecordings > shard-lifecycle.txt
 */
package org.opensearch.cluster.action.shard;

import java.lang.reflect.Constructor;
import java.net.InetAddress;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

import org.apache.lucene.util.BytesRef;
import org.opensearch.OpenSearchException;
import org.opensearch.Version;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.node.DiscoveryNodeRole;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.core.tasks.TaskId;
import org.opensearch.gateway.TransportNodesGatewayStartedShardHelper.GatewayStartedShard;
import org.opensearch.gateway.TransportNodesListGatewayStartedShards;
import org.opensearch.gateway.TransportNodesListGatewayStartedShardsBatch;
import org.opensearch.index.seqno.RetentionLease;
import org.opensearch.index.store.Store;
import org.opensearch.index.store.StoreFileMetadata;
import org.opensearch.indices.replication.checkpoint.ReplicationCheckpoint;
import org.opensearch.indices.store.ShardAttributes;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadata;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataBatch;
import org.opensearch.indices.store.TransportNodesListShardStoreMetadataHelper.StoreFilesMetadata;
import org.opensearch.transport.TransportRequest;

public final class ShardLifecycleRecordings {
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
        if (!Arrays.equals(first, second)) throw new IllegalStateException(kind + " " + desc + ": round trip differs");
        System.out.println(kind + "\t" + desc + "\t" + hex(first));
    }

    /** The StreamInput constructor of `c`, whatever its visibility. */
    @SuppressWarnings("unchecked")
    static <T> Reader<T> streamReader(Class<T> c) throws Exception {
        Constructor<T> k = c.getDeclaredConstructor(StreamInput.class);
        k.setAccessible(true);
        return in -> k.newInstance(in);
    }

    static DiscoveryNode node() throws Exception {
        return new DiscoveryNode(
            "rust-1",
            "cnVzdC1tZW1iZXItMDAwMQ",
            "ZXBoZW1lcmFsLTAwMDAwMQ",
            "127.0.0.1",
            "127.0.0.1",
            new TransportAddress(InetAddress.getByAddress(new byte[] { 127, 0, 0, 1 }), 19310),
            Collections.singletonMap("oss_storage_hybrid", "true"),
            Set.of(DiscoveryNodeRole.DATA_ROLE),
            V
        );
    }

    static ShardId shard(int id) {
        return new ShardId(new Index("logs", "bG9ncy11dWlkLTAwMDE"), id);
    }

    static <R extends TransportRequest> R parent(R request) {
        request.setParentTask(new TaskId("bWFuYWdlci0wMDAwMDAwMQ", 42));
        return request;
    }

    static StoreFileMetadata file(String name, long length, String checksum, byte[] hash) {
        return new StoreFileMetadata(name, length, checksum, org.apache.lucene.util.Version.LUCENE_10_0_0, new BytesRef(hash));
    }

    static ReplicationCheckpoint checkpoint() {
        Map<String, StoreFileMetadata> files = new HashMap<>();
        files.put("_0.cfs", file("_0.cfs", 4096, "1x2y3z", new byte[0]));
        files.put("segments_3", file("segments_3", 312, "9abc", new byte[] { 1, 2, 3 }));
        return new ReplicationCheckpoint(shard(0), 2, 3, 17, 4408, "Lucene101", files, 1766620800000L);
    }

    static Exception failure() {
        return new OpenSearchException("bucket unreachable", new IllegalStateException("head read failed"));
    }

    // ---- shard started and failed ----

    static void entries() throws Exception {
        Reader<ShardStateAction.StartedShardEntry> started = streamReader(ShardStateAction.StartedShardEntry.class);
        row("started_entry", "plain",
            new ShardStateAction.StartedShardEntry(shard(0), "YWxsb2MtMDAwMQ", 1, "after new shard recovery"), started);
        row("started_entry", "parent",
            parent(new ShardStateAction.StartedShardEntry(shard(300), "YWxsb2MtMDAwMg", 70000, "master {x} marked shard as initializing")),
            started);
        // A primary term past 2^31, where a vlong and a vint differ.
        row("started_entry", "large_term",
            new ShardStateAction.StartedShardEntry(shard(0), "YWxsb2MtMDAwMQ", 5_000_000_000L, "after peer recovery"), started);

        Reader<ShardStateAction.FailedShardEntry> failed = streamReader(ShardStateAction.FailedShardEntry.class);
        row("failed_entry", "no_failure",
            new ShardStateAction.FailedShardEntry(shard(1), "YWxsb2MtMDAwMQ", 0, "shard failure, reason [open]", null, true), failed);
        row("failed_entry", "with_failure",
            parent(new ShardStateAction.FailedShardEntry(shard(1), "YWxsb2MtMDAwMQ", 4, "failed to open", failure(), false)), failed);
        // What a Rust node sends: an OpenSearchException with no stack frames.
        OpenSearchException bare = new OpenSearchException("bucket unreachable");
        bare.setStackTrace(new StackTraceElement[0]);
        row("failed_entry", "bare_failure",
            new ShardStateAction.FailedShardEntry(shard(1), "YWxsb2MtMDAwMQ", 0, "failed to open", bare, true), failed);
    }

    // ---- gateway requests ----

    static void requests() throws Exception {
        DiscoveryNode[] nodes = new DiscoveryNode[] { node() };
        row("started_request", "plain",
            new TransportNodesListGatewayStartedShards.NodeRequest(
                new TransportNodesListGatewayStartedShards.Request(shard(0), "", nodes)),
            TransportNodesListGatewayStartedShards.NodeRequest::new);
        row("store_request", "parent_and_path",
            parent(new TransportNodesListShardStoreMetadata.NodeRequest(
                new TransportNodesListShardStoreMetadata.Request(shard(2), "/data/custom", nodes))),
            TransportNodesListShardStoreMetadata.NodeRequest::new);

        Map<ShardId, ShardAttributes> attributes = new HashMap<>();
        attributes.put(shard(0), new ShardAttributes(""));
        attributes.put(shard(1), new ShardAttributes("/data/custom"));
        row("started_batch_request", "two_shards",
            parent(new TransportNodesListGatewayStartedShardsBatch.NodeRequest(
                new TransportNodesListGatewayStartedShardsBatch.Request(nodes, attributes))),
            TransportNodesListGatewayStartedShardsBatch.NodeRequest::new);
        row("store_batch_request", "two_shards",
            new TransportNodesListShardStoreMetadataBatch.NodeRequest(
                new TransportNodesListShardStoreMetadataBatch.Request(attributes, nodes)),
            TransportNodesListShardStoreMetadataBatch.NodeRequest::new);
    }

    // ---- started shards answers ----

    static void started() throws Exception {
        Reader<TransportNodesListGatewayStartedShards.NodeGatewayStartedShards> one =
            TransportNodesListGatewayStartedShards.NodeGatewayStartedShards::new;
        row("started_response", "none",
            new TransportNodesListGatewayStartedShards.NodeGatewayStartedShards(node(), new GatewayStartedShard(null, false, null, null)),
            one);
        row("started_response", "primary",
            new TransportNodesListGatewayStartedShards.NodeGatewayStartedShards(node(),
                new GatewayStartedShard("YWxsb2MtMDAwMQ", true, null, null)), one);
        row("started_response", "checkpoint",
            new TransportNodesListGatewayStartedShards.NodeGatewayStartedShards(node(),
                new GatewayStartedShard("YWxsb2MtMDAwMQ", false, checkpoint(), null)), one);
        row("started_response", "store_exception",
            new TransportNodesListGatewayStartedShards.NodeGatewayStartedShards(node(),
                new GatewayStartedShard("YWxsb2MtMDAwMQ", true, null, failure())), one);

        Map<ShardId, GatewayStartedShard> batch = new HashMap<>();
        batch.put(shard(0), new GatewayStartedShard("YWxsb2MtMDAwMQ", true, null, null));
        batch.put(shard(1), null);
        row("started_batch_response", "two_shards",
            new TransportNodesListGatewayStartedShardsBatch.NodeGatewayStartedShardsBatch(node(), batch),
            TransportNodesListGatewayStartedShardsBatch.NodeGatewayStartedShardsBatch::new);
    }

    // ---- shard store answers ----

    static StoreFilesMetadata emptyStore(int id) {
        return new StoreFilesMetadata(shard(id), Store.MetadataSnapshot.EMPTY, Collections.emptyList());
    }

    static StoreFilesMetadata fullStore(int id) {
        Map<String, StoreFileMetadata> files = new HashMap<>();
        files.put("segments_3", file("segments_3", 312, "9abc", new byte[] { 1, 2, 3 }));
        // A file past 2^31 bytes, where a vlong and a vint differ.
        files.put("_1.cfs", file("_1.cfs", 3_000_000_000L, "4d5e", new byte[0]));
        Map<String, String> user = new HashMap<>();
        user.put("history_uuid", "aGlzdG9yeQ");
        user.put("max_seq_no", "41");
        List<RetentionLease> leases = List.of(
            new RetentionLease("peer_recovery/cnVzdC1tZW1iZXItMDAwMQ", 42, 1766620800000L, "peer recovery"));
        return new StoreFilesMetadata(shard(id), new Store.MetadataSnapshot(files, user, 42), leases);
    }

    static void store() throws Exception {
        Reader<TransportNodesListShardStoreMetadata.NodeStoreFilesMetadata> one =
            TransportNodesListShardStoreMetadata.NodeStoreFilesMetadata::new;
        row("store_response", "empty",
            new TransportNodesListShardStoreMetadata.NodeStoreFilesMetadata(node(), emptyStore(0)), one);
        row("store_response", "full",
            new TransportNodesListShardStoreMetadata.NodeStoreFilesMetadata(node(), fullStore(0)), one);

        Map<ShardId, TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadata> batch = new HashMap<>();
        batch.put(shard(0), new TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadata(emptyStore(0), null));
        batch.put(shard(1), null);
        row("store_batch_response", "empty_and_null",
            new TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadataBatch(node(), batch),
            streamReader(TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadataBatch.class));
        Map<ShardId, TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadata> failed = new HashMap<>();
        failed.put(shard(2), new TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadata(fullStore(2), failure()));
        row("store_batch_response", "exception",
            new TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadataBatch(node(), failed),
            streamReader(TransportNodesListShardStoreMetadataBatch.NodeStoreFilesMetadataBatch.class));
    }

    public static void main(String[] args) throws Exception {
        // Without the server registry Java writes every exception as a
        // NotSerializableExceptionWrapper (id 62).
        org.opensearch.OpenSearchServerException.registerExceptions();
        entries();
        requests();
        started();
        store();
    }
}
