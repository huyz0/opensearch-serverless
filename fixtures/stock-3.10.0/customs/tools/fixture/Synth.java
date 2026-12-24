package fixture;

import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;
import java.util.TreeSet;

import org.opensearch.cluster.Diffable;
import org.opensearch.cluster.RestoreInProgress;
import org.opensearch.cluster.metadata.CryptoMetadata;
import org.opensearch.cluster.metadata.RepositoriesMetadata;
import org.opensearch.cluster.metadata.RepositoryMetadata;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.snapshots.Snapshot;
import org.opensearch.snapshots.SnapshotId;
import java.util.List;
import org.opensearch.cluster.decommission.DecommissionAttribute;
import org.opensearch.cluster.decommission.DecommissionAttributeMetadata;
import org.opensearch.cluster.decommission.DecommissionStatus;
import org.opensearch.cluster.deployment.Deployment;
import org.opensearch.cluster.deployment.DeploymentMetadata;
import org.opensearch.cluster.deployment.DeploymentState;
import org.opensearch.cluster.metadata.View;
import org.opensearch.cluster.metadata.ViewMetadata;
import org.opensearch.cluster.metadata.WorkloadGroup;
import org.opensearch.cluster.metadata.WorkloadGroupMetadata;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.Settings;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.wlm.MutableWorkloadGroupFragment;
import org.opensearch.wlm.ResourceType;

/** Writes customs no REST call on a one-node cluster creates, from the 3.10.0 classes themselves. */
public class Synth {
    static Path root;

    public static void main(String[] args) throws Exception {
        root = Paths.get(args[0]);
        var d1 = new DecommissionAttributeMetadata(new DecommissionAttribute("zone", "zone-c"), "req-1");
        var d2 = new DecommissionAttributeMetadata(new DecommissionAttribute("zone", "zone-c"), DecommissionStatus.IN_PROGRESS, "req-1");
        var d3 = new DecommissionAttributeMetadata(new DecommissionAttribute("zone", "zone-c"), DecommissionStatus.SUCCESSFUL, "req-1");
        emit("decommissionedAttribute", d1, d2, d3);

        Map<String, View> v1 = new LinkedHashMap<>();
        v1.put("v1", new View("v1", "logs view", 1700000000000L, 1700000000000L, new TreeSet<>(Set.of(new View.Target("logs-*"), new View.Target("app-*")))));
        Map<String, View> v2 = new LinkedHashMap<>(v1);
        v2.put("v2", new View("v2", null, -5L, 1700000001000L, new TreeSet<>(Set.of(new View.Target("m*")))));
        Map<String, View> v3 = new LinkedHashMap<>(v2);
        v3.remove("v1");
        v3.put("v2", new View("v2", "now described", -5L, 1700000002000L, new TreeSet<>(Set.of(new View.Target("m*")))));
        emit("view", new ViewMetadata(v1), new ViewMetadata(v2), new ViewMetadata(v3));

        var dep1 = new DeploymentMetadata(Map.of("blue", new Deployment(DeploymentState.DRAIN, Map.of("zone", "zone-a"))));
        Map<String, Deployment> dm = new LinkedHashMap<>();
        dm.put("blue", new Deployment(DeploymentState.FINISH, Map.of("zone", "zone-a")));
        dm.put("green", new Deployment(DeploymentState.DRAIN, Map.of("zone", "zone-b", "rack", "r1")));
        emit("deployment", dep1, new DeploymentMetadata(dm), new DeploymentMetadata(Map.of()));

        var f1 = new MutableWorkloadGroupFragment(MutableWorkloadGroupFragment.ResiliencyMode.ENFORCED, Map.of(ResourceType.CPU, 0.4), Settings.EMPTY, null);
        var f2 = new MutableWorkloadGroupFragment(MutableWorkloadGroupFragment.ResiliencyMode.MONITOR, Map.of(ResourceType.MEMORY, 0.25), Settings.EMPTY, Settings.EMPTY);
        var f3 = new MutableWorkloadGroupFragment(MutableWorkloadGroupFragment.ResiliencyMode.SOFT, Map.of(ResourceType.CPU, 0.5, ResourceType.MEMORY, 0.5), Settings.EMPTY, Settings.EMPTY);
        Map<String, WorkloadGroup> w1 = new LinkedHashMap<>();
        w1.put("g1id", new WorkloadGroup("analytics", "g1id", f1, 1700000000000L));
        Map<String, WorkloadGroup> w2 = new LinkedHashMap<>(w1);
        w2.put("g2id", new WorkloadGroup("batch", "g2id", f2, 1700000001000L));
        Map<String, WorkloadGroup> w3 = new LinkedHashMap<>(w2);
        w3.put("g1id", new WorkloadGroup("analytics", "g1id", f3, 1700000002000L));
        emit("queryGroups", new WorkloadGroupMetadata(w1), new WorkloadGroupMetadata(w2), new WorkloadGroupMetadata(w3));

        // Numbered from 1001: these directories also hold bytes a live node recorded.
        var plain = new RepositoryMetadata("plain", "fs", Settings.builder().put("location", "/r").build(), 4L, 5L);
        var enc = new RepositoryMetadata(
            "enc", "s3", Settings.builder().put("bucket", "b").build(),
            new CryptoMetadata("kp", "aws-kms", Settings.builder().put("key_arn", "arn:k").build()));
        emitFrom(1001, "repositories", new RepositoriesMetadata(List.of(plain)), new RepositoriesMetadata(List.of(plain, enc)));

        var snap = new Snapshot("repo1", new SnapshotId("s1", "s1-uuid"));
        var shard0 = new ShardId(new Index("i", "i-uuid"), 0);
        var shard1 = new ShardId(new Index("i", "i-uuid"), 1);
        Map<ShardId, RestoreInProgress.ShardRestoreStatus> started = new LinkedHashMap<>();
        started.put(shard0, new RestoreInProgress.ShardRestoreStatus("node-a", RestoreInProgress.State.STARTED));
        started.put(shard1, new RestoreInProgress.ShardRestoreStatus(null, RestoreInProgress.State.INIT));
        Map<ShardId, RestoreInProgress.ShardRestoreStatus> failed = new LinkedHashMap<>();
        failed.put(shard0, new RestoreInProgress.ShardRestoreStatus("node-a", RestoreInProgress.State.SUCCESS));
        failed.put(shard1, new RestoreInProgress.ShardRestoreStatus("node-b", RestoreInProgress.State.FAILURE, "disk full"));
        var r1 = new RestoreInProgress.Builder().add(new RestoreInProgress.Entry("r-uuid", snap, RestoreInProgress.State.STARTED, List.of("i"), started)).build();
        var r2 = new RestoreInProgress.Builder().add(new RestoreInProgress.Entry("r-uuid", snap, RestoreInProgress.State.FAILURE, List.of("i"), failed)).build();
        emitFrom(1001, "restore", r1, r2);
    }

    @SuppressWarnings({ "unchecked", "rawtypes" })
    static void emit(String name, Diffable... values) throws Exception {
        emitFrom(1, name, values);
    }

    @SuppressWarnings({ "unchecked", "rawtypes" })
    static void emitFrom(int first, String name, Diffable... values) throws Exception {
        Path dir = root.resolve(name);
        Files.createDirectories(dir);
        for (int i = 0; i < values.length; i++) {
            int v = first + i;
            write(dir.resolve("full-" + v + ".bin"), (Writeable) values[i]);
            if (i > 0) write(dir.resolve("diff-" + (v - 1) + "-" + v + ".bin"), values[i].diff(values[i - 1]));
        }
    }

    static void write(Path file, Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        w.writeTo(out);
        Files.write(file, BytesReference.toBytes(out.bytes()));
    }
}
