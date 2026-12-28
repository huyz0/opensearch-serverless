package org.opensearch.cluster.coordination;

import java.io.PrintWriter;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.Map;

import org.opensearch.Version;
import org.opensearch.cluster.node.DiscoveryNode;
import org.opensearch.cluster.node.DiscoveryNodeRole;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.transport.TransportAddress;
import org.opensearch.core.tasks.TaskId;

/**
 * Records the messages a cluster-manager-eligible node adds to a
 * follower's, as OpenSearch 3.10.0's own classes write them: each row is a
 * name and the bytes in hex, read back and written again first. Text rows
 * are a message's UTF-8 bytes.
 */
public final class ManagerRecordings {
    interface Reader<T> { T read(StreamInput in) throws java.io.IOException; }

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
        StreamInput in = BytesReference.fromByteBuffer(java.nio.ByteBuffer.wrap(first)).streamInput();
        in.setVersion(Version.V_3_10_0);
        T back = reader.read(in);
        if (in.available() != 0) throw new IllegalStateException("bytes left reading back");
        if (!Arrays.equals(first, bytes(back))) throw new IllegalStateException("round trip differs");
        return first;
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    public static void main(String[] args) throws Exception {
        Path dir = Path.of(args[0]);
        DiscoveryNode m1 = node("m1", "m1-id", "m1-eph", 1, 9300, true);
        DiscoveryNode r1 = node("r1", "r1-id", "r1-eph", 7, 9301, false);
        try (PrintWriter w = new PrintWriter(Files.newBufferedWriter(dir.resolve("messages.txt")))) {
            w.println("pre_vote_request " + hex(roundTrip(new PreVoteRequest(m1, 7), PreVoteRequest::new)));
            PreVoteRequest withParent = new PreVoteRequest(m1, 7);
            withParent.setParentTask(new TaskId("m1-id", 42));
            w.println("pre_vote_request_with_parent " + hex(roundTrip(withParent, PreVoteRequest::new)));
            w.println("pre_vote_response " + hex(roundTrip(new PreVoteResponse(7, 6, 31), PreVoteResponse::new)));
            // PreVoteCollector.handlePreVoteRequest's refusal, as it builds it.
            String leader = "rejecting " + new PreVoteRequest(r1, 9) + " as there is already a leader";
            w.println("pre_vote_leader_text " + hex(leader.getBytes(StandardCharsets.UTF_8)));
            w.println("manager_node_text " + hex(m1.toString().getBytes(StandardCharsets.UTF_8)));
        }
    }
}
