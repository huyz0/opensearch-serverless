package fixture;

import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Instant;
import java.util.LinkedHashSet;
import java.util.Set;

import org.opensearch.cluster.Diffable;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.knn.indices.ModelGraveyard;
import org.opensearch.security.securityconf.impl.CType;
import org.opensearch.security.state.SecurityConfig;
import org.opensearch.security.state.SecurityMetadata;

/**
 * Writes the security plugin's `security` cluster-state custom and the k-NN plugin's
 * `opensearch-knn-blocked-models` metadata custom: a one-node rig runs with security disabled, and k-NN
 * blocks a model only while deleting one that was trained.
 */
public class SynthPlugins {
    public static void main(String[] args) throws Exception {
        Path root = Paths.get(args[0]);

        Instant created = Instant.ofEpochSecond(1_798_000_000L, 123_000_000);
        Set<SecurityConfig> c1 = new LinkedHashSet<>();
        c1.add(new SecurityConfig(CType.CONFIG, "hash-config-1", Instant.ofEpochSecond(1_798_000_100L, 5)));
        c1.add(new SecurityConfig(CType.ROLES, "hash-roles-1", null));
        var s1 = new SecurityMetadata(created, c1);
        Set<SecurityConfig> c2 = new LinkedHashSet<>();
        c2.add(new SecurityConfig(CType.CONFIG, "hash-config-2", Instant.ofEpochSecond(1_798_000_200L, 0)));
        c2.add(new SecurityConfig(CType.ROLES, "hash-roles-1", null));
        c2.add(new SecurityConfig(CType.TENANTS, "hash-tenants-1", Instant.ofEpochSecond(1_798_000_300L, 7)));
        var s2 = new SecurityMetadata(created, c2);
        var s3 = new SecurityMetadata(created, c2);
        series(root.resolve("cluster/security"), s1, s2, s3);

        var g1 = new ModelGraveyard(new LinkedHashSet<>(Set.of("model-1", "model-2")));
        var g2 = new ModelGraveyard(new LinkedHashSet<>(Set.of("model-2", "model-3", "model-4")));
        var g3 = new ModelGraveyard();
        series(root.resolve("metadata/opensearch-knn-blocked-models"), g1, g2, g3);
    }

    @SuppressWarnings({ "unchecked", "rawtypes" })
    static void series(Path dir, Diffable c1, Diffable c2, Diffable c3) throws Exception {
        Files.createDirectories(dir);
        write(dir.resolve("full-1.bin"), (Writeable) c1);
        write(dir.resolve("full-2.bin"), (Writeable) c2);
        write(dir.resolve("full-3.bin"), (Writeable) c3);
        write(dir.resolve("diff-1-2.bin"), c2.diff(c1));
        write(dir.resolve("diff-2-3.bin"), c3.diff(c2));
    }

    static void write(Path file, Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        w.writeTo(out);
        Files.write(file, BytesReference.toBytes(out.bytes()));
    }
}
