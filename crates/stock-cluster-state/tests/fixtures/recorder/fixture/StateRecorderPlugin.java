package fixture;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.Collection;
import java.util.Collections;
import java.util.function.Supplier;

import org.opensearch.cluster.ClusterChangedEvent;
import org.opensearch.cluster.ClusterState;
import org.opensearch.cluster.ClusterStateListener;
import org.opensearch.cluster.metadata.IndexNameExpressionResolver;
import org.opensearch.cluster.service.ClusterService;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.xcontent.NamedXContentRegistry;
import org.opensearch.env.Environment;
import org.opensearch.env.NodeEnvironment;
import org.opensearch.plugins.Plugin;
import org.opensearch.repositories.RepositoriesService;
import org.opensearch.script.ScriptService;
import org.opensearch.threadpool.ThreadPool;
import org.opensearch.transport.client.Client;
import org.opensearch.watcher.ResourceWatcherService;

/** Writes every applied cluster state, and its diff from the one before, as 3.10.0 wire bytes. */
public class StateRecorderPlugin extends Plugin {
    @Override
    public Collection<Object> createComponents(
        Client client, ClusterService clusterService, ThreadPool threadPool, ResourceWatcherService resourceWatcherService,
        ScriptService scriptService, NamedXContentRegistry xContentRegistry, Environment environment,
        NodeEnvironment nodeEnvironment, NamedWriteableRegistry namedWriteableRegistry,
        IndexNameExpressionResolver indexNameExpressionResolver, Supplier<RepositoriesService> repositoriesServiceSupplier
    ) {
        Path dir = Paths.get(System.getProperty("fixture.dir", "/tmp/state-fixtures"));
        clusterService.addListener(new ClusterStateListener() {
            @Override
            public void clusterChanged(ClusterChangedEvent event) {
                try {
                    org.opensearch.secure_sm.AccessController.doPrivilegedChecked(() -> record(event, dir));
                } catch (IOException e) {
                    throw new RuntimeException(e);
                }
            }
        });
        return Collections.emptyList();
    }

    private static void record(ClusterChangedEvent event, Path dir) throws IOException {
        Files.createDirectories(dir);
        ClusterState now = event.state();
        ClusterState before = event.previousState();
        Files.write(dir.resolve("state-" + now.version() + ".bin"), bytes(now));
        if (before.version() >= 0 && before.stateUUID().equals(now.stateUUID()) == false) {
            BytesStreamOutput out = new BytesStreamOutput();
            now.diff(before).writeTo(out);
            Files.write(dir.resolve("diff-" + before.version() + "-" + now.version() + ".bin"), BytesReference.toBytes(out.bytes()));
        }
    }

    private static byte[] bytes(ClusterState state) throws IOException {
        BytesStreamOutput out = new BytesStreamOutput();
        state.writeTo(out);
        return BytesReference.toBytes(out.bytes());
    }
}
