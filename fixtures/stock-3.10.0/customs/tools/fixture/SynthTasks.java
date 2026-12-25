package fixture;

import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.LinkedHashMap;
import java.util.Map;

import org.opensearch.OpenSearchException;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.index.Index;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.persistent.PersistentTasksCustomMetadata;
import org.opensearch.persistent.PersistentTasksCustomMetadata.Assignment;
import org.opensearch.persistent.PersistentTasksCustomMetadata.PersistentTask;
import org.opensearch.replication.task.autofollow.AutoFollowParams;
import org.opensearch.replication.task.index.IndexReplicationParams;
import org.opensearch.replication.task.shard.ShardReplicationParams;

/** Writes persistent_tasks values holding every task params and state a 3.10.0 bundle registers (cross-cluster replication's). */
public class SynthTasks {
    public static void main(String[] args) throws Exception {
        Path dir = Paths.get(args[0]).resolve("persistent_tasks");
        Files.createDirectories(dir);
        Index leader = new Index("leader-idx", "leader-uuid");
        ShardId leader0 = new ShardId(leader, 0);
        ShardId follower0 = new ShardId(new Index("follower-idx", "follower-uuid"), 0);
        var indexParams = new IndexReplicationParams("leader-cluster", leader, "follower-idx");
        var shardParams = new ShardReplicationParams("leader-cluster", leader0, follower0);
        var autoParams = new AutoFollowParams("leader-cluster", "logs-pattern");
        var node = new Assignment("node-a", "");

        var b1 = PersistentTasksCustomMetadata.builder();
        b1.addTask("replication:index:follower-idx", IndexReplicationParams.NAME, indexParams, node);
        b1.updateTaskState("replication:index:follower-idx", org.opensearch.replication.task.index.InitialState.INSTANCE);
        b1.addTask("autofollow-task", AutoFollowParams.NAME, autoParams, new Assignment(null, "waiting for a node"));
        var t1 = b1.build();

        var b2 = PersistentTasksCustomMetadata.builder(t1);
        b2.addTask("replication:0", ShardReplicationParams.NAME, shardParams, node);
        b2.updateTaskState("replication:0", org.opensearch.replication.task.shard.FollowingState.INSTANCE);
        PersistentTask<ShardReplicationParams> shardTask = new PersistentTask<>("replication:0", ShardReplicationParams.NAME, shardParams, 3L, node);
        Map<ShardId, PersistentTask<ShardReplicationParams>> following = new LinkedHashMap<>();
        following.put(follower0, shardTask);
        b2.updateTaskState("replication:index:follower-idx", new org.opensearch.replication.task.index.FollowingState(following));
        var t2 = b2.build();

        var b3 = PersistentTasksCustomMetadata.builder(t2);
        b3.updateTaskState("replication:0", new org.opensearch.replication.task.shard.FailedState(new OpenSearchException("leader shard gone")));
        b3.updateTaskState("replication:index:follower-idx", new org.opensearch.replication.task.index.FailedState(following, "shard 0 failed"));
        b3.removeTask("autofollow-task");
        var t3 = b3.build();

        write(dir.resolve("full-1.bin"), t1);
        write(dir.resolve("full-2.bin"), t2);
        write(dir.resolve("full-3.bin"), t3);
        write(dir.resolve("diff-1-2.bin"), t2.diff(t1));
        write(dir.resolve("diff-2-3.bin"), t3.diff(t2));
    }

    static void write(Path file, Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        w.writeTo(out);
        Files.write(file, BytesReference.toBytes(out.bytes()));
    }
}
