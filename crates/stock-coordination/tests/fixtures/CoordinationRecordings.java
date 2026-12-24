package org.opensearch.cluster.coordination;

import java.io.PrintWriter;
import java.net.InetAddress;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Optional;

import org.opensearch.Version;
import org.opensearch.cluster.ClusterName;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.node.DiscoveryNodeRole;
import org.opensearch.cluster.node.DiscoveryNodes;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.tasks.TaskId;
import org.opensearch.discovery.PeersRequest;
import org.opensearch.transport.BytesTransportRequest;

/**
 * Records the Zen2 coordination messages a follower sends and receives, as
 * OpenSearch 3.10.0's own classes write them. Each row is a name and the
 * bytes in hex; every message is first read back through its StreamInput
 * constructor and written again, and the two must agree.
 */
public final class CoordinationRecordings {
    interface Reader<T> { T read(org.opensearch.core.common.io.stream.StreamInput in) throws java.io.IOException; }

    static DiscoveryNode node(String name, String id, String eph, int last, int port, boolean manager) throws Exception {
        TransportAddress address = new TransportAddress(InetAddress.getByAddress(new byte[] { 10, 0, 0, (byte) last }), port);
        java.util.Set<DiscoveryNodeRole> roles = manager
            ? new HashSet<>(Arrays.asList(DiscoveryNodeRole.CLUSTER_MANAGER_ROLE))
            : new HashSet<>(Arrays.asList(DiscoveryNodeRole.DATA_ROLE, DiscoveryNodeRole.INGEST_ROLE));
        Map<String, String> attrs = manager ? Collections.emptyMap() : Collections.singletonMap("oss_storage_hybrid", "true");
        return new DiscoveryNode(name, id, eph, "host-" + name, "10.0.0." + last, address, attrs, roles, Version.V_3_10_0);
    }

    static byte[] bytes(Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(Version.V_3_10_0);
        w.writeTo(out);
        return BytesReference.toBytes(out.bytes());
    }

    static <T extends Writeable> byte[] roundTrip(Writeable w, Reader<T> reader) throws Exception {
        byte[] first = bytes(w);
        org.opensearch.core.common.io.stream.StreamInput in = BytesReference.fromByteBuffer(java.nio.ByteBuffer.wrap(first)).streamInput();
        in.setVersion(Version.V_3_10_0);
        T back = reader.read(in);
        if (in.available() != 0) throw new IllegalStateException("bytes left reading back");
        byte[] second = bytes(back);
        if (!Arrays.equals(first, second)) throw new IllegalStateException("round trip differs");
        return first;
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    public static void main(String[] args) throws Exception {
        org.opensearch.OpenSearchServerException.registerExceptions();
        Path dir = Path.of(args[0]);
        DiscoveryNode m1 = node("m1", "m1-id", "m1-eph", 1, 9300, true);
        DiscoveryNode m2 = node("m2", "m2-id", "m2-eph", 2, 9300, true);
        DiscoveryNode r1 = node("r1", "r1-id", "r1-eph", 7, 9301, false);
        TaskId parent = new TaskId("m1-id", 42);
        try (PrintWriter w = new PrintWriter(Files.newBufferedWriter(dir.resolve("messages.txt")))) {
            Join join = new Join(r1, m1, 7, 6, 31);
            w.println("join " + hex(roundTrip(join, Join::new)));
            w.println("join_request_bare " + hex(roundTrip(new JoinRequest(r1, 7, Optional.empty()), JoinRequest::new)));
            JoinRequest withJoin = new JoinRequest(r1, 7, Optional.of(join));
            withJoin.setParentTask(parent);
            w.println("join_request_with_join_and_parent " + hex(roundTrip(withJoin, JoinRequest::new)));
            w.println("start_join " + hex(roundTrip(new StartJoinRequest(m2, 8), StartJoinRequest::new)));
            w.println("peers_request " + hex(roundTrip(new PeersRequest(r1, List.of(m1, m2)), PeersRequest::new)));
            w.println("peers_response_leader " + hex(roundTrip(new PeersResponse(Optional.of(m1), List.of(), 7), PeersResponse::new)));
            w.println("peers_response_peers " + hex(roundTrip(new PeersResponse(Optional.empty(), List.of(m1, m2), 6), PeersResponse::new)));
            w.println("publish_response " + hex(roundTrip(new PublishResponse(7, 32), PublishResponse::new)));
            w.println("publish_with_join_response_bare " + hex(roundTrip(new PublishWithJoinResponse(new PublishResponse(7, 32), Optional.empty()), PublishWithJoinResponse::new)));
            w.println("publish_with_join_response_join " + hex(roundTrip(new PublishWithJoinResponse(new PublishResponse(7, 32), Optional.of(join)), PublishWithJoinResponse::new)));
            w.println("apply_commit " + hex(roundTrip(new ApplyCommitRequest(m1, 7, 32), ApplyCommitRequest::new)));
            w.println("follower_check " + hex(roundTrip(new FollowersChecker.FollowerCheckRequest(7, m1), FollowersChecker.FollowerCheckRequest::new)));
            w.println("leader_check " + hex(roundTrip(new LeaderChecker.LeaderCheckRequest(r1), LeaderChecker.LeaderCheckRequest::new)));

            // A publication as the leader sends it: the full state, then a diff on it.
            DiscoveryNodes nodes = DiscoveryNodes.builder().add(m1).add(m2).add(r1).localNodeId("m1-id").clusterManagerNodeId("m1-id").build();
            Metadata metadata = Metadata.builder()
                .clusterUUID("cluster-uuid-1")
                .clusterUUIDCommitted(true)
                .coordinationMetadata(CoordinationMetadata.builder().term(7).build())
                .build();
            ClusterState before = ClusterState.builder(new ClusterName("stock")).version(31).stateUUID("state-uuid-31")
                .nodes(nodes).metadata(metadata).build();
            ClusterState after = ClusterState.builder(before).version(32).stateUUID("state-uuid-32")
                .nodes(DiscoveryNodes.builder(nodes).remove("m2-id")).build();
            w.println("state_full_raw " + hex(bytes(before)));
            w.println("state_diff_raw " + hex(bytes(after.diff(before))));
            BytesReference full = CompressedStreamUtils.createCompressedStream(Version.V_3_10_0, out -> { out.writeBoolean(true); before.writeTo(out); });
            BytesReference diff = CompressedStreamUtils.createCompressedStream(Version.V_3_10_0, out -> { out.writeBoolean(false); after.diff(before).writeTo(out); });
            w.println("publish_full " + hex(roundTrip(new BytesTransportRequest(full, Version.V_3_10_0), BytesTransportRequest::new)));
            w.println("publish_diff " + hex(roundTrip(new BytesTransportRequest(diff, Version.V_3_10_0), BytesTransportRequest::new)));
            BytesReference validate = CompressedStreamUtils.createCompressedStream(Version.V_3_10_0, before::writeTo);
            w.println("validate_compressed " + hex(roundTrip(new BytesTransportRequest(validate, Version.V_3_10_0), BytesTransportRequest::new)));
            w.println("validate_plain " + hex(bytes(new ValidateJoinRequest(before))));
            w.println("rejected " + hex(exception(new CoordinationStateRejectedException("incoming term 6 does not match current term 7"))));
            w.println("illegal_argument " + hex(exception(new IllegalArgumentException("unknown custom [x]"))));
            w.println("illegal_state " + hex(exception(new IllegalStateException("bad state"))));
            w.println("incompatible " + hex(exception(new org.opensearch.cluster.IncompatibleClusterStateVersionException("have no local cluster state"))));
        }
    }

    static byte[] exception(Exception e) throws Exception {
        e.setStackTrace(new StackTraceElement[0]);
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(Version.V_3_10_0);
        out.writeException(e);
        return BytesReference.toBytes(out.bytes());
    }
}
