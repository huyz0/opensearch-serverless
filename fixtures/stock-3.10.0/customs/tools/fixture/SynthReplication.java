package fixture;

import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import org.opensearch.cluster.metadata.Metadata;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.replication.metadata.state.BulkReplicationTaskMetadata;
import org.opensearch.replication.metadata.state.BulkTaskState;
import org.opensearch.replication.metadata.state.ReplicationStateMetadata;
import org.opensearch.replication.task.bulk.FailedIndex;

/**
 * Writes cross-cluster replication's replication_metadata and bulk_replication_task values: a one-node
 * cluster has no leader to replicate from, so the plugin never writes them there.
 */
public class SynthReplication {
    public static void main(String[] args) throws Exception {
        Path root = Paths.get(args[0]);

        Map<String, Map<String, String>> d1 = new LinkedHashMap<>();
        d1.put("follower-a", params("RUNNING", "leader-cluster", "leader-a"));
        var r1 = new ReplicationStateMetadata(d1);
        Map<String, Map<String, String>> d2 = new LinkedHashMap<>(d1);
        d2.put("follower-b", params("RUNNING", "leader-cluster", "leader-b"));
        d2.put("follower-a", params("PAUSED", "leader-cluster", "leader-a"));
        var r2 = new ReplicationStateMetadata(d2);
        Map<String, Map<String, String>> d3 = new LinkedHashMap<>(d2);
        d3.remove("follower-a");
        var r3 = new ReplicationStateMetadata(d3);
        series(root.resolve("replication_metadata"), r1, r2, r3);

        var b1 = new BulkReplicationTaskMetadata(new BulkTaskState("bulk-1", "START", "logs-*", 1_798_000_000_123L, 2, 0, 3, 0, List.of()));
        var b2 = new BulkReplicationTaskMetadata(new BulkTaskState("bulk-1", "START", "logs-*", 1_798_000_000_123L, 4, 1, 2, 3,
            List.of(new FailedIndex("logs-bad", "leader index missing"))));
        var b3 = BulkReplicationTaskMetadata.Companion.getEMPTY();
        series(root.resolve("bulk_replication_task"), b1, b2, b3);
    }

    static Map<String, String> params(String state, String alias, String leader) {
        Map<String, String> p = new LinkedHashMap<>();
        p.put("REPLICATION_LAST_KNOWN_OVERALL_STATE", state);
        p.put("leader_alias", alias);
        p.put("leader_index", leader);
        return p;
    }

    static void series(Path dir, Metadata.Custom c1, Metadata.Custom c2, Metadata.Custom c3) throws Exception {
        Files.createDirectories(dir);
        write(dir.resolve("full-1.bin"), c1);
        write(dir.resolve("full-2.bin"), c2);
        write(dir.resolve("full-3.bin"), c3);
        write(dir.resolve("diff-1-2.bin"), c2.diff(c1));
        write(dir.resolve("diff-2-3.bin"), c3.diff(c2));
    }

    static void write(Path file, Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        w.writeTo(out);
        Files.write(file, BytesReference.toBytes(out.bytes()));
    }
}
