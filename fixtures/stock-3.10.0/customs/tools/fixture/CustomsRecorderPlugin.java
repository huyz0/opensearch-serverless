package fixture;

import java.io.IOException;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.function.Supplier;

import org.opensearch.cluster.ClusterChangedEvent;
import org.opensearch.cluster.ClusterStateListener;
import org.opensearch.cluster.Diffable;
import org.opensearch.cluster.metadata.IndexNameExpressionResolver;
import org.opensearch.cluster.service.ClusterService;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.xcontent.NamedXContentRegistry;
import org.opensearch.env.Environment;
import org.opensearch.env.NodeEnvironment;
import org.opensearch.plugins.Plugin;
import org.opensearch.repositories.RepositoriesService;
import org.opensearch.script.ScriptService;
import org.opensearch.threadpool.ThreadPool;
import org.opensearch.transport.client.Client;
import org.opensearch.watcher.ResourceWatcherService;

/**
 * Writes each cluster-state custom that changed, in full and as a diff from the one before, as 3.10.0
 * wire bytes, and the node's named-writeable registry names.
 */
public class CustomsRecorderPlugin extends Plugin {
    @Override
    public Collection<Object> createComponents(
        Client client, ClusterService clusterService, ThreadPool threadPool, ResourceWatcherService resourceWatcherService,
        ScriptService scriptService, NamedXContentRegistry xContentRegistry, Environment environment,
        NodeEnvironment nodeEnvironment, NamedWriteableRegistry namedWriteableRegistry,
        IndexNameExpressionResolver indexNameExpressionResolver, Supplier<RepositoriesService> repositoriesServiceSupplier
    ) {
        Path dir = Paths.get(System.getProperty("fixture.dir", "/tmp/customs-fixtures"));
        clusterService.addListener(new ClusterStateListener() {
            @Override
            public void clusterChanged(ClusterChangedEvent event) {
                try {
                    org.opensearch.secure_sm.AccessController.doPrivilegedChecked(() -> {
                        Files.createDirectories(dir);
                        long v = event.state().version();
                        long b = event.previousState().version();
                        record(dir.resolve("metadata"), event.previousState().metadata().customs(), event.state().metadata().customs(), b, v);
                        record(dir.resolve("cluster"), event.previousState().customs(), event.state().customs(), b, v);
                        names(namedWriteableRegistry, dir.resolve("registry.tsv"));
                    });
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            }
        });
        return Collections.emptyList();
    }

    @SuppressWarnings({ "unchecked", "rawtypes" })
    private static void record(Path dir, Map<String, ?> before, Map<String, ?> now, long b, long v) throws IOException {
        for (Map.Entry<String, ?> e : now.entrySet()) {
            Object prev = before.get(e.getKey());
            if (e.getValue().equals(prev)) continue;
            Path d = dir.resolve(e.getKey());
            Files.createDirectories(d);
            BytesStreamOutput out = new BytesStreamOutput();
            ((Writeable) e.getValue()).writeTo(out);
            Files.write(d.resolve("full-" + v + ".bin"), BytesReference.toBytes(out.bytes()));
            if (prev != null) {
                BytesStreamOutput diff = new BytesStreamOutput();
                ((Diffable) e.getValue()).diff((Diffable) prev).writeTo(diff);
                Files.write(d.resolve("diff-" + b + "-" + v + ".bin"), BytesReference.toBytes(diff.bytes()));
            }
        }
    }

    private static void names(NamedWriteableRegistry registry, Path file) throws Exception {
        Field f = NamedWriteableRegistry.class.getDeclaredField("registry");
        f.setAccessible(true);
        Map<Class<?>, Map<String, ?>> map = (Map<Class<?>, Map<String, ?>>) f.get(registry);
        List<String> lines = new ArrayList<>();
        for (Map.Entry<Class<?>, Map<String, ?>> c : map.entrySet()) {
            for (String n : c.getValue().keySet()) {
                lines.add(c.getKey().getName() + "\t" + n);
            }
        }
        Collections.sort(lines);
        Files.write(file, String.join("\n", lines).concat("\n").getBytes(StandardCharsets.UTF_8));
    }
}
