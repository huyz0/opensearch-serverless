package org.opensearch.index.store;

import java.nio.file.Paths;
import java.util.Map;
import java.util.TreeMap;

import org.apache.logging.log4j.LogManager;
import org.apache.lucene.index.SegmentInfos;
import org.apache.lucene.store.Directory;
import org.apache.lucene.store.FSDirectory;
import org.apache.lucene.util.BytesRef;

/**
 * Prints what stock OpenSearch 3.10.0's peer recovery says of a shard
 * directory's last commit (`Store.MetadataSnapshot.loadMetadata`): every
 * file with its length, checksum, writing version and hash, the commit user
 * data and the document count; then the version an empty commit is named by.
 */
public final class StoreMetadata {
    public static void main(String[] args) throws Exception {
        try (Directory dir = FSDirectory.open(Paths.get(args[0]))) {
            SegmentInfos infos = SegmentInfos.readLatestCommit(dir);
            Store.MetadataSnapshot.LoadedMetadata md =
                Store.MetadataSnapshot.loadMetadata(infos, dir, LogManager.getLogger(StoreMetadata.class));
            for (Map.Entry<String, StoreFileMetadata> e : new TreeMap<>(md.fileMetadata).entrySet()) {
                StoreFileMetadata f = e.getValue();
                System.out.println("file " + f.name() + " length=" + f.length() + " checksum=" + f.checksum()
                    + " written_by=" + f.writtenBy() + " hash=" + hex(f.hash()));
            }
            for (Map.Entry<String, String> e : new TreeMap<>(md.userData).entrySet()) {
                System.out.println("user_data " + e.getKey() + "=" + e.getValue());
            }
            System.out.println("num_docs " + md.numDocs);
        }
        System.out.println("empty_commit_version "
            + org.opensearch.Version.CURRENT.minimumIndexCompatibilityVersion().luceneVersion);
    }

    private static String hex(BytesRef b) {
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < b.length; i++) {
            s.append(String.format("%02x", b.bytes[b.offset + i] & 0xff));
        }
        return s.toString();
    }
}
