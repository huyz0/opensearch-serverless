package org.opensearch.index.engine;

import java.nio.charset.StandardCharsets;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

import org.apache.lucene.index.CheckIndex;
import org.apache.lucene.index.DirectoryReader;
import org.apache.lucene.index.IndexCommit;
import org.apache.lucene.index.LeafReader;
import org.apache.lucene.index.LeafReaderContext;
import org.apache.lucene.index.NumericDocValues;
import org.apache.lucene.index.SoftDeletesDirectoryReaderWrapper;
import org.apache.lucene.index.StoredFields;
import org.apache.lucene.document.Document;
import org.apache.lucene.store.Directory;
import org.apache.lucene.store.FSDirectory;
import org.apache.lucene.util.Bits;
import org.apache.lucene.util.BytesRef;
import org.opensearch.index.mapper.Uid;

/**
 * Dumps a shard's Lucene index as stock OpenSearch 3.10.0's Lucene reads it:
 * CheckIndex's verdict, the last commit's user data, then every live
 * document (soft deletes applied) by id: sequence number, primary term,
 * version, routing and source. Ids and segment names that differ between
 * two writers are printed apart, so two dumps of the same operations compare.
 */
public final class ShardDump {
    public static void main(String[] args) throws Exception {
        try (Directory dir = FSDirectory.open(Paths.get(args[0]))) {
            try (CheckIndex check = new CheckIndex(dir)) {
                check.setLevel(CheckIndex.Level.MIN_LEVEL_FOR_INTEGRITY_CHECKS);
                CheckIndex.Status status = check.checkIndex();
                System.out.println("check_index clean=" + status.clean);
            }
            List<IndexCommit> commits = DirectoryReader.listCommits(dir);
            IndexCommit last = commits.get(commits.size() - 1);
            Map<String, String> data = new TreeMap<>(last.getUserData());
            for (Map.Entry<String, String> e : data.entrySet()) {
                String v = e.getKey().endsWith("_uuid") ? "<uuid " + e.getValue().length() + ">" : e.getValue();
                System.out.println("commit " + e.getKey() + "=" + v);
            }
            try (DirectoryReader reader = new SoftDeletesDirectoryReaderWrapper(DirectoryReader.open(last), "__soft_deletes")) {
                Map<String, String> docs = new TreeMap<>();
                for (LeafReaderContext ctx : reader.leaves()) {
                    LeafReader leaf = ctx.reader();
                    Bits live = leaf.getLiveDocs();
                    NumericDocValues seq = leaf.getNumericDocValues("_seq_no");
                    NumericDocValues term = leaf.getNumericDocValues("_primary_term");
                    NumericDocValues version = leaf.getNumericDocValues("_version");
                    StoredFields stored = leaf.storedFields();
                    for (int d = 0; d < leaf.maxDoc(); d++) {
                        if (live != null && live.get(d) == false) {
                            continue;
                        }
                        Document doc = stored.document(d);
                        BytesRef id = doc.getBinaryValue("_id");
                        if (id == null) {
                            continue; // a nested child or a no-op tombstone
                        }
                        long s = seq.advanceExact(d) ? seq.longValue() : -99;
                        long t = term.advanceExact(d) ? term.longValue() : -99;
                        long v = version.advanceExact(d) ? version.longValue() : -99;
                        BytesRef src = doc.getBinaryValue("_source");
                        String routing = doc.get("_routing");
                        String name = Uid.decodeId(id.bytes, id.offset, id.length);
                        docs.put(name, "seq_no=" + s + " term=" + t + " version=" + v + " routing=" + routing
                            + " source=" + (src == null ? "null" : new String(src.bytes, src.offset, src.length, StandardCharsets.UTF_8)));
                    }
                }
                System.out.println("live_docs " + reader.numDocs());
                for (Map.Entry<String, String> e : docs.entrySet()) {
                    System.out.println("doc " + e.getKey() + " " + e.getValue());
                }
            }
        }
    }
}
