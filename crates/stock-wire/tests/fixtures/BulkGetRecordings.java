/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for the
 * shard bulk, get and multi-get messages, plus generic values and doc value
 * formats, at version 3.10.0. Each row is `kind<TAB>description<TAB>hex`.
 * Every message is also read back through its StreamInput constructor and
 * written again; that second form, which can differ (a bulk item read with
 * the shard's id writes its index thin), is a row of its own.
 *
 * Compile and run against the 3.10.0 jars from Maven Central (see README.md
 * in this directory):
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out BulkGetRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.get.BulkGetRecordings > bulk-get.txt
 */
package org.opensearch.action.get;

import org.opensearch.Version;
import org.opensearch.action.DocWriteRequest;
import org.opensearch.action.DocWriteResponse;
import org.opensearch.action.bulk.BulkItemRequest;
import org.opensearch.action.bulk.BulkItemResponse;
import org.opensearch.action.bulk.BulkShardRequest;
import org.opensearch.action.bulk.BulkShardResponse;
import org.opensearch.action.delete.DeleteRequest;
import org.opensearch.action.delete.DeleteResponse;
import org.opensearch.action.index.IndexRequest;
import org.opensearch.action.index.IndexResponse;
import org.opensearch.action.support.ActiveShardCount;
import org.opensearch.action.support.WriteRequest.RefreshPolicy;
import org.opensearch.action.support.replication.ReplicationResponse;
import org.opensearch.action.support.replication.TransportReplicationAction.ConcreteReplicaRequest;
import org.opensearch.action.support.replication.TransportReplicationAction.ConcreteShardRequest;
import org.opensearch.action.update.UpdateRequest;
import org.opensearch.action.update.UpdateResponse;
import org.opensearch.common.document.DocumentField;
import org.opensearch.common.geo.GeoPoint;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.io.stream.Streamables;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.common.xcontent.XContentType;
import org.opensearch.core.common.bytes.BytesArray;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.text.Text;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.core.rest.RestStatus;
import org.opensearch.core.tasks.TaskId;
import org.opensearch.index.VersionType;
import org.opensearch.index.engine.DocumentMissingException;
import org.opensearch.index.engine.VersionConflictEngineException;
import org.opensearch.index.get.GetResult;
import org.opensearch.index.mapper.MapperParsingException;
import org.opensearch.script.Script;
import org.opensearch.script.ScriptType;
import org.opensearch.search.DocValueFormat;
import org.opensearch.search.fetch.subphase.FetchSourceContext;

import java.lang.reflect.Constructor;
import java.math.BigInteger;
import java.time.Instant;
import java.time.ZoneId;
import java.time.ZonedDateTime;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Date;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;

public class BulkGetRecordings {
    static final Version V = Version.V_3_10_0;
    static final ShardId SHARD = new ShardId("logs", "uuid-logs", 2);

    interface Body {
        void write(BytesStreamOutput out) throws Exception;
    }

    interface Reader<T> {
        T read(StreamInput in) throws Exception;
    }

    static byte[] bytes(Body body) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.setVersion(V);
        body.write(out);
        return out.bytes().toBytesRef().bytes.length == out.size()
            ? out.bytes().toBytesRef().bytes
            : Arrays.copyOf(out.bytes().toBytesRef().bytes, out.size());
    }

    static String hex(byte[] b) {
        StringBuilder s = new StringBuilder();
        for (byte x : b) s.append(String.format("%02x", x));
        return s.toString();
    }

    static void row(String kind, String desc, byte[] b) {
        System.out.println(kind + "\t" + desc + "\t" + hex(b));
    }

    static StreamInput in(byte[] b) {
        StreamInput in = StreamInput.wrap(b);
        in.setVersion(V);
        return in;
    }

    /** Writes, reads back, and writes again; records both forms (the second only when it differs). */
    static <T extends Writeable> void message(String kind, String desc, T value, Reader<T> reader) throws Exception {
        byte[] first = bytes(value::writeTo);
        row(kind, desc, first);
        StreamInput in = in(first);
        T back = reader.read(in);
        if (in.available() != 0) throw new AssertionError(kind + ": " + in.available() + " bytes left");
        byte[] second = bytes(back::writeTo);
        if (!Arrays.equals(first, second)) {
            row(kind, desc + ";reread", second);
            StreamInput again = in(second);
            byte[] third = bytes(reader.read(again)::writeTo);
            if (!Arrays.equals(second, third)) throw new AssertionError(kind + ": not stable after a reread");
        }
    }

    @SuppressWarnings("unchecked")
    static <T> T construct(Class<T> type, Class<?>[] args, Object... values) throws Exception {
        Constructor<T> c = type.getDeclaredConstructor(args);
        c.setAccessible(true);
        return c.newInstance(values);
    }

    static Map<String, Object> ordered(Object... kv) {
        Map<String, Object> m = new LinkedHashMap<>();
        for (int i = 0; i < kv.length; i += 2) m.put((String) kv[i], kv[i + 1]);
        return m;
    }

    public static void main(String[] args) throws Exception {
        Streamables.registerStreamables();
        org.opensearch.OpenSearchServerException.registerExceptions();
        generic();
        formats();
        bulk();
        get();
    }

    static void generic() throws Exception {
        Map<String, Object> hash = new HashMap<>();
        hash.put("b", 2L);
        hash.put("a", "x");
        Object[][] values = {
            { "null", null },
            { "string", "héllo ☃ 😀" },
            { "int", -7 },
            { "long", 1L << 40 },
            { "float", 1.5f },
            { "float_nan", Float.intBitsToFloat(0x7fc00001) },
            { "double", -2.25d },
            { "bool", true },
            { "byte_array", new byte[] { 1, 2, 3 } },
            { "list", Arrays.asList(1, null, "s") },
            { "object_array", new Object[] { false, 3L } },
            { "linked_map", ordered("z", 1, "a", List.of(2, 3)) },
            { "hash_map", hash },
            { "byte", (byte) -1 },
            { "date", new Date(1700000000000L) },
            { "zoned", ZonedDateTime.ofInstant(Instant.ofEpochMilli(5), ZoneId.of("Europe/Paris")) },
            { "bytes_reference", new BytesArray(new byte[] { 9, 9 }) },
            { "text", new Text("txt") },
            { "short", (short) -300 },
            { "int_array", new int[] { 1, -1 } },
            { "long_array", new long[] { Long.MIN_VALUE } },
            { "float_array", new float[] { 0.5f } },
            { "double_array", new double[] { Double.MAX_VALUE } },
            { "bytes_ref", new org.apache.lucene.util.BytesRef("ab") },
            { "linked_set", new LinkedHashSet<>(List.of("x", "y")) },
            { "big_integer", new BigInteger("18446744073709551616") },
            { "geo_point", new GeoPoint(1.5, -2.0) },
            { "nested", ordered("m", ordered("l", List.of(ordered("k", "v")))) } };
        for (Object[] v : values) {
            byte[] b = bytes(out -> out.writeGenericValue(v[1]));
            Object back = in(b).readGenericValue();
            byte[] again = bytes(out -> out.writeGenericValue(back));
            if (!Arrays.equals(b, again)) throw new AssertionError("generic " + v[0]);
            row("generic", (String) v[0], b);
        }
    }

    static void formats() throws Exception {
        DocValueFormat[] formats = {
            DocValueFormat.RAW, DocValueFormat.BINARY, DocValueFormat.GEOHASH, DocValueFormat.GEOTILE, DocValueFormat.BOOLEAN,
            DocValueFormat.IP, DocValueFormat.UNSIGNED_LONG_SHIFTED, DocValueFormat.UNSIGNED_LONG,
            new DocValueFormat.Decimal("#.##"),
            new DocValueFormat.DateTime(
                org.opensearch.common.time.DateFormatter.forPattern("strict_date_optional_time||epoch_millis"),
                ZoneId.of("UTC"),
                org.opensearch.index.mapper.DateFieldMapper.Resolution.NANOSECONDS
            ) };
        for (DocValueFormat f : formats) {
            row("format", f.getWriteableName(), bytes(out -> out.writeNamedWriteable(f)));
        }
    }

    static IndexRequest indexItem() {
        IndexRequest r = new IndexRequest("logs").id("1")
            .routing("r1")
            .setPipeline("pipe")
            .source(ordered("msg", "hello", "n", 1), XContentType.JSON)
            .setIfSeqNo(4)
            .setIfPrimaryTerm(2)
            .opType(DocWriteRequest.OpType.CREATE);
        return r;
    }

    static BulkItemRequest[] items(boolean withResponses) {
        IndexRequest plain = new IndexRequest("logs").id("2").source("{\"a\":1}", XContentType.JSON);
        IndexRequest external = new IndexRequest("logs").id("6").source("{}", XContentType.JSON).version(9).versionType(VersionType.EXTERNAL);
        DeleteRequest delete = new DeleteRequest("logs", "3").routing("r3");
        UpdateRequest doc = new UpdateRequest("logs", "4").doc(ordered("n", 2), XContentType.JSON)
            .upsert(ordered("n", 0), XContentType.JSON)
            .fetchSource(new FetchSourceContext(true, new String[] { "n" }, new String[0]))
            .retryOnConflict(3)
            .docAsUpsert(false);
        UpdateRequest script = new UpdateRequest("logs", "5").script(
            new Script(ScriptType.INLINE, "painless", "ctx._source.n += params.n", ordered("n", 1))
        ).scriptedUpsert(true).upsert(ordered("n", 0), XContentType.JSON);
        UpdateRequest stored = new UpdateRequest("logs", "7").script(new Script(ScriptType.STORED, null, "my-script", Map.of()));
        DocWriteRequest<?>[] reqs = { indexItem(), plain, delete, doc, script, stored, external };
        BulkItemRequest[] out = new BulkItemRequest[reqs.length];
        for (int i = 0; i < reqs.length; i++) {
            BulkItemResponse response = null;
            if (withResponses) {
                DocWriteResponse r = reqs[i] instanceof DeleteRequest
                    ? new DeleteResponse(SHARD, reqs[i].id(), 10 + i, 3, 1, true)
                    : new IndexResponse(SHARD, reqs[i].id(), 10 + i, 3, 1, true);
                r.setShardInfo(new ReplicationResponse.ShardInfo(2, 1));
                response = new BulkItemResponse(i, reqs[i].opType(), r);
            }
            out[i] = new BulkItemRequest(i * 2, reqs[i], response);
        }
        return out;
    }

    static void bulk() throws Exception {
        BulkShardRequest plain = new BulkShardRequest(SHARD, RefreshPolicy.WAIT_UNTIL, items(false));
        plain.setParentTask(new TaskId("node-1", 7));
        plain.timeout(TimeValue.timeValueSeconds(30));
        plain.waitForActiveShards(ActiveShardCount.from(2));
        java.lang.reflect.Method routed = org.opensearch.action.support.replication.ReplicationRequest.class.getDeclaredMethod("routedBasedOnClusterVersion", long.class);
        routed.setAccessible(true);
        routed.invoke(plain, 42L);
        Reader<BulkShardRequest> read = BulkShardRequest::new;
        message("bulk_shard", "items=7;refresh=wait_until;parent=node-1:7", plain, read);

        BulkShardRequest empty = new BulkShardRequest(SHARD, RefreshPolicy.NONE, new BulkItemRequest[] { null, new BulkItemRequest(1, new DeleteRequest("other", "x")) });
        message("bulk_shard", "items=2;null_item;other_index", empty, read);

        BulkShardRequest primary = new BulkShardRequest(SHARD, RefreshPolicy.IMMEDIATE, items(false));
        message("bulk_shard_primary", "alloc=alloc-1;term=3", new ConcreteShardRequest<>(primary, "alloc-1", 3),
            in -> new ConcreteShardRequest<>(BulkShardRequest::new, in));

        BulkShardRequest replica = new BulkShardRequest(SHARD, RefreshPolicy.NONE, items(true));
        message("bulk_shard_replica", "alloc=alloc-2;term=3;gcp=10;max_seq_no=12",
            new ConcreteReplicaRequest<>(replica, "alloc-2", 3, 10, 12), in -> new ConcreteReplicaRequest<>(BulkShardRequest::new, in));

        // Responses.
        List<BulkItemResponse> responses = new ArrayList<>();
        IndexResponse created = new IndexResponse(SHARD, "1", 10, 3, 1, true);
        created.setShardInfo(new ReplicationResponse.ShardInfo(2, 2));
        created.setForcedRefresh(true);
        responses.add(new BulkItemResponse(0, DocWriteRequest.OpType.CREATE, created));
        DeleteResponse missing = new DeleteResponse(SHARD, "3", 11, 3, 2, false);
        missing.setShardInfo(new ReplicationResponse.ShardInfo(3, 1, new ReplicationResponse.ShardInfo.Failure(
            SHARD, "node-9", new IllegalStateException("replica gone"), RestStatus.INTERNAL_SERVER_ERROR, false)));
        responses.add(new BulkItemResponse(1, DocWriteRequest.OpType.DELETE, missing));
        UpdateResponse noop = new UpdateResponse(SHARD, "4", 12, 3, 4, DocWriteResponse.Result.NOOP);
        noop.setShardInfo(new ReplicationResponse.ShardInfo(0, 0));
        responses.add(new BulkItemResponse(2, DocWriteRequest.OpType.UPDATE, noop));
        UpdateResponse updated = new UpdateResponse(SHARD, "5", 13, 3, 5, DocWriteResponse.Result.UPDATED);
        updated.setShardInfo(new ReplicationResponse.ShardInfo(1, 1));
        updated.setGetResult(new GetResult("logs", "5", 13, 3, 5, true, new BytesArray("{\"n\":2}"), Map.of(), Map.of()));
        responses.add(new BulkItemResponse(3, DocWriteRequest.OpType.UPDATE, updated));
        responses.add(new BulkItemResponse(4, DocWriteRequest.OpType.INDEX, new BulkItemResponse.Failure("logs", "6",
            new VersionConflictEngineException(SHARD, "6", "version conflict, current version [3] is different than the one provided [2]"))));
        responses.add(new BulkItemResponse(5, DocWriteRequest.OpType.UPDATE, new BulkItemResponse.Failure("logs", "7",
            new DocumentMissingException(SHARD, "7"), 7, 2)));
        responses.add(new BulkItemResponse(6, DocWriteRequest.OpType.INDEX, new BulkItemResponse.Failure("logs", "8",
            new MapperParsingException("failed to parse field [n]", new IllegalArgumentException("For input string: \"x\"")))));
        BulkShardResponse response = new BulkShardResponse(SHARD, responses.toArray(new BulkItemResponse[0]), 1234567L, 3);
        response.setShardInfo(new ReplicationResponse.ShardInfo(2, 2));
        Constructor<BulkShardResponse> rc = BulkShardResponse.class.getDeclaredConstructor(StreamInput.class);
        rc.setAccessible(true);
        message("bulk_shard_response", "items=7;ewma=1234567;queue=3", response, rc::newInstance);
    }

    static void setShard(Object request) throws Exception {
        java.lang.reflect.Field f = org.opensearch.action.support.single.shard.SingleShardRequest.class.getDeclaredField("internalShardId");
        f.setAccessible(true);
        f.set(request, SHARD);
    }

    static void get() throws Exception {
        GetRequest req = new GetRequest("logs", "1").routing("r1").preference("_local").realtime(false).refresh(true)
            .storedFields("a", "b").version(5).versionType(VersionType.EXTERNAL_GTE)
            .fetchSourceContext(new FetchSourceContext(true, new String[] { "a*" }, new String[] { "b" }));
        req.setParentTask(new TaskId("node-1", 9));
        setShard(req);
        message("get_shard", "id=1;routing=r1;stored=a,b", req, GetRequest::new);
        message("get_shard", "id=2;plain", new GetRequest("logs", "2"), GetRequest::new);

        Map<String, DocumentField> fields = new LinkedHashMap<>();
        fields.put("tags", new DocumentField("tags", List.of("a", "b")));
        Map<String, DocumentField> meta = new LinkedHashMap<>();
        meta.put("_routing", new DocumentField("_routing", List.of("r1")));
        GetResponse found = new GetResponse(new GetResult("logs", "1", 4, 2, 5, true, new BytesArray("{\"a\":1}"), fields, meta));
        message("get_response", "found;fields=1;meta=1", found, GetResponse::new);
        message("get_response", "not_found", new GetResponse(new GetResult("logs", "9", -2, 0, -1, false, null, null, null)), GetResponse::new);

        MultiGetRequest mget = new MultiGetRequest();
        MultiGetShardRequest shardReq = new MultiGetShardRequest(mget, "logs", 2);
        shardReq.add(0, new MultiGetRequest.Item("logs", "1").routing("r1"));
        shardReq.add(3, new MultiGetRequest.Item("logs", "2").storedFields("f").version(2).versionType(VersionType.EXTERNAL));
        shardReq.add(5, new MultiGetRequest.Item("logs", "3").fetchSourceContext(FetchSourceContext.DO_NOT_FETCH_SOURCE));
        shardReq.preference("_primary");
        shardReq.realtime(true);
        setShard(shardReq);
        message("mget_shard", "items=3", shardReq, MultiGetShardRequest::new);

        MultiGetShardResponse shardResp = new MultiGetShardResponse();
        shardResp.add(0, found);
        shardResp.add(3, new MultiGetResponse.Failure("logs", "2", new VersionConflictEngineException(SHARD, "2", "conflict")));
        shardResp.add(5, new GetResponse(new GetResult("logs", "3", -2, 0, -1, false, null, null, null)));
        message("mget_shard_response", "items=3;failure=1", shardResp, MultiGetShardResponse::new);
    }
}
