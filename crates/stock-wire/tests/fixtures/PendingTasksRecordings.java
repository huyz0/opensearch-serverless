/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for
 * `cluster:monitor/task`: the pending cluster tasks request and its answer,
 * at version 3.10.0. Each row is `kind<TAB>description<TAB>hex`. Every
 * message is read back through its StreamInput constructor and written
 * again, and the two must agree.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out PendingTasksRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.admin.cluster.tasks.PendingTasksRecordings > pending-tasks.txt
 */
package org.opensearch.action.admin.cluster.tasks;

import java.util.Arrays;
import java.util.List;

import org.opensearch.Version;
import org.opensearch.cluster.service.PendingClusterTask;
import org.opensearch.common.Priority;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.text.Text;
import org.opensearch.core.tasks.TaskId;

public final class PendingTasksRecordings {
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
        PendingClusterTasksRequest plain = new PendingClusterTasksRequest();
        row("request", "plain", plain, PendingClusterTasksRequest::new);
        PendingClusterTasksRequest asked = new PendingClusterTasksRequest();
        asked.setParentTask(new TaskId("bWFuYWdlci0wMDAwMDAwMQ", 42));
        asked.clusterManagerNodeTimeout(TimeValue.timeValueSeconds(45));
        asked.local(true);
        row("request", "parent_timeout_local", asked, PendingClusterTasksRequest::new);
        row("response", "empty", new PendingClusterTasksResponse(List.of()), PendingClusterTasksResponse::new);
        row(
            "response",
            "two",
            new PendingClusterTasksResponse(
                List.of(
                    new PendingClusterTask(7, Priority.URGENT, new Text("create-index [logs], cause [api]"), 1234, true, 56),
                    new PendingClusterTask(300, Priority.LANGUID, new Text("cluster_reroute(später)"), 99_000_000_000L, false, 0)
                )
            ),
            PendingClusterTasksResponse::new
        );
    }
}
