/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for
 * `indices:monitor/settings/get`: the get settings request and its answer,
 * at version 3.10.0. Each row is `kind<TAB>description<TAB>hex`. Every
 * message is read back through its StreamInput constructor and written
 * again, and the two must agree.
 *
 * Compile and run against the 3.10.0 jars (see README.md in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out GetSettingsRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.admin.indices.settings.get.GetSettingsRecordings > get-settings.txt
 */
package org.opensearch.action.admin.indices.settings.get;

import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import org.opensearch.Version;
import org.opensearch.action.support.IndicesOptions;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.tasks.TaskId;

public final class GetSettingsRecordings {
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
        row("request", "plain", new GetSettingsRequest(), GetSettingsRequest::new);
        // What `_cat/indices` sends.
        GetSettingsRequest cat = new GetSettingsRequest().indices("logs*", "-logs-old")
            .indicesOptions(IndicesOptions.fromOptions(false, true, true, true, true))
            .names("index.search.throttled");
        cat.local(false);
        cat.clusterManagerNodeTimeout(TimeValue.timeValueSeconds(30));
        cat.setParentTask(new TaskId("bWFuYWdlci0wMDAwMDAwMQ", 42));
        row("request", "cat_indices", cat, GetSettingsRequest::new);
        GetSettingsRequest all = new GetSettingsRequest().indices("a", "b")
            .indicesOptions(IndicesOptions.strictExpandOpenAndForbidClosed())
            .names("index.number_of_*", "index.uuid")
            .humanReadable(true)
            .includeDefaults(true);
        all.local(true);
        row("request", "human_defaults_local", all, GetSettingsRequest::new);

        row("response", "empty", new GetSettingsResponse(Map.of(), Map.of()), GetSettingsResponse::new);
        Map<String, Settings> two = new LinkedHashMap<>();
        two.put(
            "logs",
            Settings.builder()
                .put("index.number_of_replicas", "1")
                .put("index.number_of_shards", "2")
                .putList("index.routing.allocation.include._name", List.of("a", "b"))
                .putNull("index.blocks.write")
                .put("index.provided_name", "logs")
                .build()
        );
        two.put("über", Settings.EMPTY);
        row("response", "two", new GetSettingsResponse(two, Map.of()), GetSettingsResponse::new);
    }
}
