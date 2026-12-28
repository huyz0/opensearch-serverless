/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for
 * peer recovery and for the replicated syncs a primary sends its copies:
 * every recovery request and answer, the primary context a relocation hands
 * off, the global checkpoint and retention lease syncs, the resync a
 * promoted primary sends (bare and wrapped for the replica phase) and
 * ReplicationResponse, at version 3.10.0. Each row is
 * `kind<TAB>description<TAB>hex`. Every message is read back through its
 * StreamInput constructor and written again, and the two must agree.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out RecoveryRecordings.java
 *   java -cp "$CP:out" org.opensearch.indices.recovery.RecoveryRecordings > recovery.txt
 */
package org.opensearch.indices.recovery;

import java.lang.reflect.Constructor;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

import org.apache.lucene.util.BytesRef;
import org.opensearch.OpenSearchException;
import org.opensearch.Version;
import org.opensearch.action.resync.ResyncReplicationRequest;
import org.opensearch.action.resync.ResyncReplicationResponse;
import org.opensearch.action.support.WriteRequest;
import org.opensearch.action.support.replication.ReplicationResponse;
import org.opensearch.action.support.replication.TransportReplicationAction.ConcreteReplicaRequest;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.node.DiscoveryNodeRole;
import org.opensearch.cluster.routing.IndexShardRoutingTable;
import org.opensearch.cluster.routing.RecoverySource;
import org.opensearch.cluster.routing.ShardRouting;
import org.opensearch.cluster.routing.UnassignedInfo;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesArray;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.core.tasks.TaskId;
import org.opensearch.index.seqno.GlobalCheckpointSyncAction;
import org.opensearch.index.seqno.ReplicationTracker;
import org.opensearch.index.seqno.RetentionLease;
import org.opensearch.index.seqno.RetentionLeaseBackgroundSyncAction;
import org.opensearch.index.seqno.RetentionLeaseSyncAction;
import org.opensearch.index.seqno.RetentionLeases;
import org.opensearch.index.store.Store;
import org.opensearch.index.store.StoreFileMetadata;
import org.opensearch.index.translog.Translog;
import org.opensearch.transport.TransportRequest;

public final class RecoveryRecordings {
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

    /** `w` read back once: its maps in the order a reader's HashMap iterates them. */
    static <T extends Writeable> T canonical(Writeable w, Reader<T> reader) throws Exception {
        StreamInput in = StreamInput.wrap(bytes(w));
        in.setVersion(V);
        return reader.read(in);
    }

    /** The StreamInput constructor of `c`, whatever its visibility. */
    static <T> Reader<T> streamReader(Class<T> c) throws Exception {
        Constructor<T> k = c.getDeclaredConstructor(StreamInput.class);
        k.setAccessible(true);
        return in -> k.newInstance(in);
    }

    static DiscoveryNode node(String name, int port) throws Exception {
        return new DiscoveryNode(
            name,
            name + "-aWQtMDAwMQ",
            name + "-ZXBoZW1lcmFs",
            "127.0.0.1",
            "127.0.0.1",
            new TransportAddress(InetAddress.getByAddress(new byte[] { 127, 0, 0, 1 }), port),
            Collections.singletonMap("shard_indexing_pressure_enabled", "true"),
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

    static Store.MetadataSnapshot snapshot() {
        Map<String, StoreFileMetadata> files = new LinkedHashMap<>();
        files.put("_0.cfs", file("_0.cfs", 4096, "1x2y3z", new byte[0]));
        files.put("segments_3", file("segments_3", 312, "9abc", new byte[] { 1, 2, 3 }));
        Map<String, String> user = new LinkedHashMap<>();
        user.put("history_uuid", "aGlzdG9yeQ");
        user.put("local_checkpoint", "41");
        user.put("max_seq_no", "41");
        user.put("translog_uuid", "dHJhbnNsb2c");
        // Read back once, so the maps are in the order a reader's HashMap
        // iterates them and a second round trip gives the same bytes.
        try {
            StreamInput in = StreamInput.wrap(bytes(new Store.MetadataSnapshot(files, user, 42)));
            in.setVersion(V);
            return new Store.MetadataSnapshot(in);
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }

    static RetentionLeases leases() {
        return new RetentionLeases(
            3,
            7,
            List.of(
                new RetentionLease("peer_recovery/node-a", 42, 1766620800000L, "peer recovery"),
                new RetentionLease("replication", 0, 0, "ccr")
            )
        );
    }

    static List<Translog.Operation> operations() {
        return List.of(
            new Translog.Index("1", 40, 3, 2, "{\"a\":1}".getBytes(StandardCharsets.UTF_8), null, -1),
            new Translog.Index("x9", 41, 3, 1, "{\"b\":\"\u00e9\"}".getBytes(StandardCharsets.UTF_8), "r1", 1766620800000L),
            new Translog.Delete("1", 42, 3, 3, "r1"),
            new Translog.Delete("2", 43, 3, 1, null),
            new Translog.NoOp(44, 3, "filling gaps")
        );
    }

    // ---- recovery ----

    static void recovery() throws Exception {
        row("start", "empty_store",
            parent(new StartRecoveryRequest(shard(0), "YWxsb2MtMDAwMQ", node("node-a", 9300), node("node-b", 9301),
                Store.MetadataSnapshot.EMPTY, false, 1, -2)),
            streamReader(StartRecoveryRequest.class));
        row("start", "relocation_with_files",
            new StartRecoveryRequest(shard(3), "YWxsb2MtMDAwMg", node("node-a", 9300), node("node-b", 9301),
                snapshot(), true, 1L << 40, 42),
            streamReader(StartRecoveryRequest.class));
        row("reestablish", "plain",
            parent(new ReestablishRecoveryRequest(7, shard(1), "YWxsb2MtMDAwMQ")),
            streamReader(ReestablishRecoveryRequest.class));
        row("response", "files_and_ops",
            new RecoveryResponse(List.of("_0.cfs", "segments_3"), List.of(4096L, 312L), List.of("_0.si"), List.of(380L),
                4788, 380, 12, 0, 3, 5, 9),
            streamReader(RecoveryResponse.class));
        row("response", "empty",
            new RecoveryResponse(List.of(), List.of(), List.of(), List.of(), 0, 0, 0, 0, 0, 0, 0),
            streamReader(RecoveryResponse.class));
        row("files_info", "plain",
            new RecoveryFilesInfoRequest(1, 0, shard(0), List.of("_0.cfs", "segments_3"), List.of(4096L, 312L),
                List.of("_0.si"), List.of(380L), 5),
            streamReader(RecoveryFilesInfoRequest.class));
        row("file_chunk", "first",
            new FileChunkRequest(1, 1, shard(0), file("_0.cfs", 4096, "1x2y3z", new byte[0]), 0,
                new BytesArray(new byte[] { 0x3f, (byte) 0xd7, 0x6c, 0x17, 0, 1 }), false, 5, 0),
            streamReader(FileChunkRequest.class));
        row("file_chunk", "last",
            new FileChunkRequest(1, 2, shard(0), file("segments_3", 312, "9abc", new byte[] { 1, 2, 3 }), 300,
                new BytesArray(new byte[12]), true, 5, 1_500_000L),
            streamReader(FileChunkRequest.class));
        row("clean_files", "plain",
            new RecoveryCleanFilesRequest(1, 3, shard(0), snapshot(), 5, 41),
            streamReader(RecoveryCleanFilesRequest.class));
        row("clean_files", "no_checkpoint",
            new RecoveryCleanFilesRequest(1, 3, shard(0), Store.MetadataSnapshot.EMPTY, 0, -2),
            streamReader(RecoveryCleanFilesRequest.class));
        row("prepare_translog", "plain",
            new RecoveryPrepareForTranslogOperationsRequest(1, 4, shard(0), 5),
            streamReader(RecoveryPrepareForTranslogOperationsRequest.class));
        row("translog_ops", "every_kind",
            new RecoveryTranslogOperationsRequest(1, 5, shard(0), operations(), 5, 1766620800000L, 43, leases(), 4),
            streamReader(RecoveryTranslogOperationsRequest.class));
        row("translog_ops", "none",
            new RecoveryTranslogOperationsRequest(1, 5, shard(0), List.of(), 0, -1, -2, RetentionLeases.EMPTY, 1),
            streamReader(RecoveryTranslogOperationsRequest.class));
        row("translog_ops_response", "plain", new RecoveryTranslogOperationsResponse(44),
            streamReader(RecoveryTranslogOperationsResponse.class));
        row("translog_ops_response", "none", new RecoveryTranslogOperationsResponse(-1),
            streamReader(RecoveryTranslogOperationsResponse.class));
        row("finalize", "plain",
            new RecoveryFinalizeRecoveryRequest(1, 6, shard(0), 44, -2),
            streamReader(RecoveryFinalizeRecoveryRequest.class));
        row("finalize", "trim",
            new RecoveryFinalizeRecoveryRequest(1, 6, shard(0), 44, 44),
            streamReader(RecoveryFinalizeRecoveryRequest.class));

        ShardId shard = shard(0);
        UnassignedInfo created = new UnassignedInfo(UnassignedInfo.Reason.INDEX_CREATED, "created");
        ShardRouting primary = ShardRouting.newUnassigned(shard, true, RecoverySource.EmptyStoreRecoverySource.INSTANCE, created)
            .initialize("node-a-aWQtMDAwMQ", null, -1)
            .moveToStarted()
            .relocate("node-b-aWQtMDAwMQ", 4788);
        ShardRouting replica = ShardRouting.newUnassigned(shard, false, RecoverySource.PeerRecoverySource.INSTANCE, created)
            .initialize("node-c-aWQtMDAwMQ", null, -1)
            .moveToStarted();
        IndexShardRoutingTable table = new IndexShardRoutingTable.Builder(shard).addShard(primary).addShard(replica).build();
        Map<String, ReplicationTracker.CheckpointState> checkpoints = new LinkedHashMap<>();
        checkpoints.put(primary.allocationId().getId(), new ReplicationTracker.CheckpointState(44, 44, true, true, true));
        checkpoints.put(replica.allocationId().getId(), new ReplicationTracker.CheckpointState(43, 44, true, true, true));
        checkpoints.put(primary.allocationId().getRelocationId(), new ReplicationTracker.CheckpointState(-1, -2, false, true, false));
        Reader<RecoveryHandoffPrimaryContextRequest> handoff = streamReader(RecoveryHandoffPrimaryContextRequest.class);
        row("handoff", "relocation",
            canonical(parent(new RecoveryHandoffPrimaryContextRequest(2, shard,
                new ReplicationTracker.PrimaryContext(17, checkpoints, table))), handoff),
            handoff);
    }

    // ---- replicated syncs ----

    static void syncs() throws Exception {
        GlobalCheckpointSyncAction.Request checkpoint = new GlobalCheckpointSyncAction.Request(shard(0));
        row("checkpoint_sync", "plain", checkpoint, streamReader(GlobalCheckpointSyncAction.Request.class));
        Reader<GlobalCheckpointSyncAction.Request> checkpointReader = streamReader(GlobalCheckpointSyncAction.Request.class);
        row("checkpoint_sync_replica", "plain",
            new ConcreteReplicaRequest<>(checkpoint, "YWxsb2MtMDAwMQ", 3, 44, 43),
            in -> new ConcreteReplicaRequest<>(i -> {
                try {
                    return checkpointReader.read(i);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            }, in));

        RetentionLeaseSyncAction.Request leaseSync = new RetentionLeaseSyncAction.Request(shard(0), leases());
        row("lease_sync", "plain", leaseSync, streamReader(RetentionLeaseSyncAction.Request.class));
        row("lease_sync", "empty",
            new RetentionLeaseSyncAction.Request(shard(2), RetentionLeases.EMPTY),
            streamReader(RetentionLeaseSyncAction.Request.class));
        row("lease_background_sync", "plain",
            parent(new RetentionLeaseBackgroundSyncAction.Request(shard(0), leases())),
            streamReader(RetentionLeaseBackgroundSyncAction.Request.class));

        Reader<ResyncReplicationRequest> resyncReader = streamReader(ResyncReplicationRequest.class);
        ResyncReplicationRequest resync = new ResyncReplicationRequest(
            shard(0), 44, 1766620800000L, operations().toArray(new Translog.Operation[0]));
        row("resync", "every_kind", resync, resyncReader);
        ResyncReplicationRequest trimOnly = new ResyncReplicationRequest(shard(1), -2, -1, new Translog.Operation[0]);
        trimOnly.setRefreshPolicy(WriteRequest.RefreshPolicy.IMMEDIATE);
        row("resync", "none", trimOnly, resyncReader);
        row("resync_replica", "every_kind",
            new ConcreteReplicaRequest<>(resync, "YWxsb2MtMDAwMg", 4, 44, 43),
            in -> new ConcreteReplicaRequest<>(i -> {
                try {
                    return resyncReader.read(i);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            }, in));

        ReplicationResponse plain = new ReplicationResponse();
        plain.setShardInfo(new ReplicationResponse.ShardInfo(2, 2));
        row("replication_response", "two_copies", plain, ReplicationResponse::new);
        ResyncReplicationResponse failed = new ResyncReplicationResponse();
        failed.setShardInfo(new ReplicationResponse.ShardInfo(3, 2, new ReplicationResponse.ShardInfo.Failure(
            shard(0), "node-c-aWQtMDAwMQ", new OpenSearchException("copy gone"),
            org.opensearch.core.rest.RestStatus.INTERNAL_SERVER_ERROR, false)));
        row("replication_response", "a_failure", failed, ResyncReplicationResponse::new);
    }

    public static void main(String[] args) throws Exception {
        org.opensearch.OpenSearchServerException.registerExceptions();
        recovery();
        syncs();
    }
}
