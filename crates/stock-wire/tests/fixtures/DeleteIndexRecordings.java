/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for
 * `indices:admin/delete`: the delete index request, at version 3.10.0.
 * Each row is `kind<TAB>description<TAB>hex`. Every message is read back
 * through its StreamInput constructor and written again, and the two must
 * agree.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out DeleteIndexRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.admin.indices.delete.DeleteIndexRecordings > delete-index.txt
 */
package org.opensearch.action.admin.indices.delete;

import java.util.Arrays;

import org.opensearch.Version;
import org.opensearch.action.support.IndicesOptions;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.tasks.TaskId;

public final class DeleteIndexRecordings {
    static final Version V = Version.V_3_10_0;

    interface Reader<T> {
        T read(StreamInput in) throws Exception;
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    static byte[] bytes(Writeable w) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(V);
        w.writeTo(out);
        return BytesReference.toBytes(out.bytes());
    }

    static <T extends Writeable> void row(String kind, String desc, Writeable w, Reader<T> reader) throws Exception {
        byte[] first = bytes(w);
        StreamInput in = StreamInput.wrap(first);
        in.setVersion(V);
        T back = reader.read(in);
        if (in.available() != 0) throw new IllegalStateException(kind + " " + desc + ": bytes left reading back");
        byte[] second = bytes(back);
        if (!Arrays.equals(first, second)) throw new IllegalStateException(kind + " " + desc + ": round trip differs");
        System.out.println(kind + "\t" + desc + "\t" + hex(first));
    }

    public static void main(String[] args) throws Exception {
        // What `DELETE /logs` sends: the defaults.
        row("request", "plain", new DeleteIndexRequest("logs"), DeleteIndexRequest::new);
        // A forwarded delete with its own time-outs and options.
        DeleteIndexRequest forwarded = new DeleteIndexRequest("logs-*", "-logs-keep");
        forwarded.timeout(TimeValue.timeValueSeconds(5));
        forwarded.clusterManagerNodeTimeout(TimeValue.timeValueMinutes(1));
        forwarded.indicesOptions(IndicesOptions.fromOptions(false, true, true, true, true, false, true, false));
        forwarded.setParentTask(new TaskId("bWFuYWdlci0wMDAwMDAwMQ", 42));
        row("request", "forwarded", forwarded, DeleteIndexRequest::new);
        // No wait for acks, unavailable indices ignored.
        DeleteIndexRequest lenient = new DeleteIndexRequest("a", "b");
        lenient.timeout(TimeValue.MINUS_ONE);
        lenient.indicesOptions(IndicesOptions.fromOptions(true, true, true, false, false, false, true, false));
        row("request", "no_ack_wait", lenient, DeleteIndexRequest::new);
    }
}
