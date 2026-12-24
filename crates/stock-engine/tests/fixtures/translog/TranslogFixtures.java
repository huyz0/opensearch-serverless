/*
 * Records translog directories written by stock OpenSearch 3.10.0, and dumps
 * any translog directory (Java- or Rust-written) as the operations Java reads.
 *
 * Compile and run against the jars of the 3.10.0 distribution (see README.md):
 *   javac -cp "$OS/lib/*" -d out TranslogFixtures.java
 *   java -cp "out:$OS/lib/*" org.opensearch.index.translog.TranslogFixtures write <dir>
 *   java -cp "out:$OS/lib/*" org.opensearch.index.translog.TranslogFixtures dump <translog dir>
 *
 * It sits in the translog package to read Checkpoint's package-private fields.
 */
package org.opensearch.index.translog;

import org.opensearch.Version;
import org.opensearch.cluster.metadata.IndexMetadata;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.util.BigArrays;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.index.IndexSettings;

import java.io.IOException;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HexFormat;
import java.util.List;
import java.util.concurrent.atomic.AtomicLong;
import java.util.stream.Stream;

public final class TranslogFixtures {
    static final ShardId SHARD = new ShardId("idx", "_na_", 0);
    static final String UUID = "fixture-translog-uuid-0001";

    public static void main(String[] args) throws Exception {
        if (args.length == 2 && args[0].equals("write")) {
            write(Paths.get(args[1]));
        } else if (args.length == 2 && args[0].equals("dump")) {
            System.out.print(dump(Paths.get(args[1])));
        } else {
            throw new IllegalArgumentException("usage: write <dir> | dump <translog dir>");
        }
    }

    static IndexSettings indexSettings() {
        Settings settings = Settings.builder()
            .put(IndexMetadata.SETTING_VERSION_CREATED, Version.CURRENT)
            .put(IndexMetadata.SETTING_NUMBER_OF_SHARDS, 1)
            .put(IndexMetadata.SETTING_NUMBER_OF_REPLICAS, 0)
            .build();
        return new IndexSettings(IndexMetadata.builder("idx").settings(settings).build(), Settings.EMPTY);
    }

    static LocalTranslog open(Path dir, String uuid, TranslogDeletionPolicy policy, AtomicLong gcp, AtomicLong term) throws IOException {
        TranslogConfig config = new TranslogConfig(SHARD, dir, indexSettings(), BigArrays.NON_RECYCLING_INSTANCE, "node", false);
        return new LocalTranslog(config, uuid, policy, gcp::get, term::get, seqNo -> {}, TranslogOperationHelper.DEFAULT);
    }

    static byte[] json(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    /** One generation of each operation kind, after the empty generation 1 createEmptyTranslog makes. */
    static void oneGen(Path dir) throws IOException {
        Translog.createEmptyTranslog(dir, SHARD, -1, 1, UUID, null);
        AtomicLong gcp = new AtomicLong(-1);
        AtomicLong term = new AtomicLong(1);
        try (LocalTranslog t = open(dir, UUID, new DefaultTranslogDeletionPolicy(-1, -1, 0), gcp, term)) {
            t.add(new Translog.Index("1", 0, 1, 1, json("{\"f\":\"a\"}"), null, -1));
            t.add(new Translog.Index("\u00e9\u20ac\ud83d\ude00", 1, 1, 1, json("{\"f\":\"\u00e9\"}"), "r\u00e9", 1700000000000L));
            t.add(new Translog.Delete("1", 2, 1, 2, "r1"));
            t.add(new Translog.Delete("2", 3, 1, 1, null));
            t.add(new Translog.NoOp(4, 1, "no-op reason"));
            t.add(new Translog.Index("big", 5, 1, 3, json("{\"f\":\"" + "x".repeat(2000) + "\"}"), null, -1));
            gcp.set(3);
            t.sync();
        }
    }

    /** Three term-1 generations, a term-2 generation, trimmed operations, a re-written seq#, and a trimmed-away first file. */
    static void multiGen(Path dir) throws IOException {
        Translog.createEmptyTranslog(dir, SHARD, -1, 1, UUID, null);
        AtomicLong gcp = new AtomicLong(-1);
        AtomicLong term = new AtomicLong(1);
        TranslogDeletionPolicy policy = new DefaultTranslogDeletionPolicy(-1, -1, 0);
        try (LocalTranslog t = open(dir, UUID, policy, gcp, term)) {
            for (int i = 0; i <= 2; i++) {
                t.add(new Translog.Index("d" + i, i, 1, 1, json("{\"n\":" + i + "}"), null, -1));
            }
            gcp.set(1);
            t.rollGeneration();
            for (int i = 3; i <= 7; i++) {
                t.add(new Translog.Index("d" + i, i, 1, 1, json("{\"n\":" + i + "}"), null, -1));
            }
            gcp.set(5);
            t.rollGeneration();
            term.set(2);
            t.rollGeneration();
            t.trimOperations(2, 5);
            t.add(new Translog.Index("d6", 6, 2, 2, json("{\"n\":66}"), "rt", -1));
            t.add(new Translog.Delete("d7", 7, 2, 2, null));
            t.add(new Translog.NoOp(8, 2, "filled gap"));
            t.add(new Translog.Index("d3", 3, 2, 1, json("{\"n\":3}"), null, -1));
            gcp.set(8);
            policy.setLocalCheckpointOfSafeCommit(2);
            t.trimUnreferencedReaders();
            t.sync();
        }
    }

    static void write(Path out) throws IOException {
        Files.createDirectories(out);
        Path oneGen = out.resolve("one-gen");
        oneGen(oneGen);
        Path multiGen = out.resolve("multi-gen");
        multiGen(multiGen);

        // A crash after the operations reached the file but before the checkpoint did: one whole
        // operation and a torn one past the checkpoint's offset, which every reader must ignore.
        Path torn = out.resolve("torn-tail");
        oneGen(torn);
        Checkpoint ckp = Checkpoint.read(torn.resolve(Translog.CHECKPOINT_FILE_NAME));
        Path tlog = torn.resolve(Translog.getFilename(ckp.generation));
        byte[] bytes = Files.readAllBytes(tlog);
        int headerLen = TranslogHeader.headerSizeInBytes(UUID);
        int firstOpLen = 4 + readBEInt(bytes, headerLen);
        byte[] firstOp = java.util.Arrays.copyOfRange(bytes, headerLen, headerLen + firstOpLen);
        Files.write(tlog, firstOp, StandardOpenOption.APPEND);
        Files.write(tlog, java.util.Arrays.copyOf(firstOp, firstOpLen / 2), StandardOpenOption.APPEND);

        // A checkpoint whose checksum no longer matches.
        Path badCkp = out.resolve("damaged-checkpoint");
        oneGen(badCkp);
        flip(badCkp.resolve(Translog.CHECKPOINT_FILE_NAME), 30);

        // An operation inside the checkpoint's range whose checksum no longer matches.
        Path badOp = out.resolve("damaged-operation");
        oneGen(badOp);
        Checkpoint badOpCkp = Checkpoint.read(badOp.resolve(Translog.CHECKPOINT_FILE_NAME));
        flip(badOp.resolve(Translog.getFilename(badOpCkp.generation)), headerLen + 12);

        for (String name : List.of("one-gen", "multi-gen", "torn-tail", "damaged-checkpoint", "damaged-operation")) {
            Files.writeString(out.resolve(name + ".java.txt"), dump(out.resolve(name)));
        }
    }

    static int readBEInt(byte[] b, int at) {
        return ((b[at] & 0xff) << 24) | ((b[at + 1] & 0xff) << 16) | ((b[at + 2] & 0xff) << 8) | (b[at + 3] & 0xff);
    }

    static void flip(Path file, int at) throws IOException {
        byte[] b = Files.readAllBytes(file);
        b[at] ^= 0x01;
        Files.write(file, b);
    }

    static String ckp(Checkpoint c) {
        return "offset=" + c.offset + " numOps=" + c.numOps + " generation=" + c.generation + " minSeqNo=" + c.minSeqNo
            + " maxSeqNo=" + c.maxSeqNo + " globalCheckpoint=" + c.globalCheckpoint + " minTranslogGeneration="
            + c.minTranslogGeneration + " trimmedAboveSeqNo=" + c.trimmedAboveSeqNo;
    }

    static String str(String s) {
        return s == null ? "-" : HexFormat.of().formatHex(s.getBytes(StandardCharsets.UTF_8));
    }

    static String op(Translog.Operation op) {
        if (op instanceof Translog.Index i) {
            return "index seqNo=" + i.seqNo() + " term=" + i.primaryTerm() + " id=" + str(i.id()) + " version=" + i.version()
                + " autoGeneratedIdTimestamp=" + i.getAutoGeneratedIdTimestamp() + " routing=" + str(i.routing()) + " source="
                + HexFormat.of().formatHex(i.source().toBytesRef().bytes, i.source().toBytesRef().offset,
                    i.source().toBytesRef().offset + i.source().length());
        } else if (op instanceof Translog.Delete d) {
            return "delete seqNo=" + d.seqNo() + " term=" + d.primaryTerm() + " id=" + str(d.id()) + " version=" + d.version()
                + " routing=" + str(d.routing());
        } else {
            Translog.NoOp n = (Translog.NoOp) op;
            return "noop seqNo=" + n.seqNo() + " term=" + n.primaryTerm() + " reason=" + str(n.reason());
        }
    }

    /** The files as found, then the operations a newly opened translog's snapshot returns, or the error it throws. */
    static String dump(Path dir) throws IOException {
        StringBuilder sb = new StringBuilder();
        List<Path> files;
        try (Stream<Path> s = Files.list(dir)) {
            files = new ArrayList<>(s.sorted(Comparator.comparing(Path::toString)).toList());
        }
        String uuid = null;
        for (Path f : files) {
            String name = f.getFileName().toString();
            String line;
            try {
                if (name.endsWith(".ckp")) {
                    line = ckp(Checkpoint.read(f));
                } else if (name.endsWith(".tlog")) {
                    try (FileChannel ch = FileChannel.open(f, StandardOpenOption.READ)) {
                        TranslogHeader h = TranslogHeader.read(f, ch);
                        uuid = h.getTranslogUUID();
                        line = "uuid=" + h.getTranslogUUID() + " term=" + h.getPrimaryTerm() + " size=" + Files.size(f);
                    }
                } else {
                    continue;
                }
            } catch (Exception e) {
                line = "error " + e.getClass().getSimpleName();
            }
            sb.append("file ").append(name).append(' ').append(line).append('\n');
        }
        Path copy = Files.createTempDirectory("translog-dump");
        for (Path f : files) {
            Files.copy(f, copy.resolve(f.getFileName()));
        }
        long term = 0;
        for (Path f : files) {
            if (f.getFileName().toString().endsWith(".tlog")) {
                try (FileChannel ch = FileChannel.open(f, StandardOpenOption.READ)) {
                    term = Math.max(term, TranslogHeader.read(f, ch).getPrimaryTerm());
                } catch (Exception e) {
                    // reported above
                }
            }
        }
        AtomicLong gcp = new AtomicLong(-2);
        AtomicLong termRef = new AtomicLong(term);
        try (LocalTranslog t = open(copy, uuid, new DefaultTranslogDeletionPolicy(-1, -1, 0), gcp, termRef)) {
            try (Translog.Snapshot snap = t.newSnapshot()) {
                Translog.Operation op;
                while ((op = snap.next()) != null) {
                    sb.append("op ").append(op(op)).append('\n');
                }
                sb.append("snapshot total=").append(snap.totalOperations()).append(" skipped=").append(snap.skippedOperations()).append('\n');
            }
        } catch (Exception e) {
            sb.append("error ").append(e.getClass().getSimpleName()).append('\n');
        }
        return sb.toString();
    }
}
