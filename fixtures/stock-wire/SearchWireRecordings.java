/*
 * Records what stock OpenSearch 3.10.0's own classes put on the wire for the
 * search shard phases, for crates/stock-wire/tests/search/.
 *
 * Each row is `name<TAB>hex`: the body of a transport message after the
 * frame's variable header, as the class's writeTo writes it at 3.10.0. Every
 * row is read back with the class's own StreamInput constructor and written
 * again, and the recorder stops unless the bytes are the same, so a row is
 * bytes Java both writes and reads.
 *
 * It sits in package org.opensearch.action.search to reach the free-context
 * messages, which are package-private. Compile and run it against the
 * opensearch 3.10.0 jars and their dependencies from Maven Central (see
 * docs/specs/stock-shard-wire-search/SPEC.md):
 *
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out fixtures/stock-wire/SearchWireRecordings.java
 *   java -cp "$CP:out" org.opensearch.action.search.SearchWireRecordings crates/stock-wire/tests/fixtures/search.txt
 */
package org.opensearch.action.search;

import org.apache.lucene.search.Explanation;
import org.apache.lucene.search.FieldDoc;
import org.apache.lucene.search.ScoreDoc;
import org.apache.lucene.search.SortField;
import org.apache.lucene.search.TopDocs;
import org.apache.lucene.search.TopFieldDocs;
import org.apache.lucene.search.TotalHits;
import org.apache.lucene.util.BytesRef;
import org.opensearch.Version;
import org.opensearch.action.OriginalIndices;
import org.opensearch.action.support.IndicesOptions;
import org.opensearch.common.document.DocumentField;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.lucene.search.TopDocsAndMaxScore;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.core.common.bytes.BytesArray;
import org.opensearch.core.common.bytes.BytesReference;
import org.opensearch.core.common.io.stream.NamedWriteableAwareStreamInput;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.core.common.io.stream.Writeable;
import org.opensearch.core.common.text.Text;
import org.opensearch.core.index.shard.ShardId;
import org.opensearch.core.tasks.TaskId;
import org.opensearch.index.query.QueryBuilders;
import org.opensearch.search.DocValueFormat;
import org.opensearch.search.RescoreDocIds;
import org.opensearch.search.Scroll;
import org.opensearch.search.SearchHit;
import org.opensearch.search.SearchHits;
import org.opensearch.search.SearchModule;
import org.opensearch.search.SearchShardTarget;
import org.opensearch.search.SearchSortValues;
import org.opensearch.search.SearchSortValuesAndFormats;
import org.opensearch.search.SearchService;
import org.opensearch.search.aggregations.InternalAggregation;
import org.opensearch.search.aggregations.InternalAggregations;
import org.opensearch.search.aggregations.metrics.InternalMax;
import org.opensearch.search.builder.SearchSourceBuilder;
import org.opensearch.search.fetch.FetchSearchResult;
import org.opensearch.search.fetch.QueryFetchSearchResult;
import org.opensearch.search.fetch.ShardFetchRequest;
import org.opensearch.search.fetch.ShardFetchSearchRequest;
import org.opensearch.search.fetch.subphase.highlight.HighlightField;
import org.opensearch.search.internal.AliasFilter;
import org.opensearch.search.internal.ShardSearchContextId;
import org.opensearch.search.internal.ShardSearchRequest;
import org.opensearch.search.query.QuerySearchResult;
import org.opensearch.search.sort.MinAndMax;
import org.opensearch.search.sort.SortOrder;
import org.opensearch.search.sort.NestedSortBuilder;
import org.opensearch.search.sort.ScriptSortBuilder;
import org.opensearch.search.sort.SortBuilders;
import org.opensearch.search.sort.SortMode;
import org.opensearch.search.fetch.StoredFieldsContext;
import org.opensearch.search.fetch.subphase.highlight.HighlightBuilder;
import org.opensearch.script.Script;
import org.apache.lucene.search.grouping.CollapseTopFieldDocs;

import java.io.IOException;
import java.io.PrintWriter;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeSet;

public final class SearchWireRecordings {
    private static final Version V = Version.V_3_10_0;
    private static NamedWriteableRegistry registry;
    private static PrintWriter out;

    private SearchWireRecordings() {}

    private static String hex(BytesReference bytes) {
        StringBuilder sb = new StringBuilder();
        byte[] b = BytesReference.toBytes(bytes);
        for (byte x : b) {
            sb.append(String.format("%02x", x & 0xff));
        }
        return sb.toString();
    }

    /** Writes `value`, reads it back with `reader`, writes that again, and records the bytes if both match. */
    private static void row(String name, Writeable value, Writeable.Reader<? extends Writeable> reader) throws IOException {
        BytesStreamOutput first = new BytesStreamOutput();
        first.setVersion(V);
        value.writeTo(first);
        StreamInput in = new NamedWriteableAwareStreamInput(first.bytes().streamInput(), registry);
        in.setVersion(V);
        Writeable back = reader.read(in);
        if (in.available() != 0) {
            throw new IllegalStateException(name + ": " + in.available() + " bytes left after reading");
        }
        BytesStreamOutput second = new BytesStreamOutput();
        second.setVersion(V);
        back.writeTo(second);
        if (first.bytes().equals(second.bytes()) == false) {
            throw new IllegalStateException(name + ": bytes differ after a read and a write");
        }
        out.println(name + "\t" + hex(first.bytes()));
    }

    private static final TaskId PARENT = new TaskId("node-1", 7);
    private static final ShardId SHARD = new ShardId("logs", "uuid-1", 2);
    private static final OriginalIndices ORIGINAL = new OriginalIndices(new String[] { "logs" }, IndicesOptions.lenientExpandOpen());

    private static SearchSourceBuilder basicSource() {
        return new SearchSourceBuilder().query(
            QueryBuilders.boolQuery()
                .must(QueryBuilders.termQuery("user", "kimchy"))
                .filter(QueryBuilders.rangeQuery("ts").gte(10).lt(20))
        ).from(0).size(10).fetchSource(new String[] { "a" }, new String[] { "b" }).trackTotalHitsUpTo(10_000).timeout(TimeValue.timeValueSeconds(5));
    }

    private static ShardSearchRequest basicRequest() {
        SearchRequest search = new SearchRequest("logs").source(basicSource()).allowPartialSearchResults(true);
        ShardSearchRequest r = new ShardSearchRequest(ORIGINAL, search, SHARD, 5, AliasFilter.EMPTY, 1.0f, 1_735_000_000_000L, null, new String[0]);
        r.setParentTask(PARENT);
        return r;
    }

    private static ShardSearchRequest fullRequest() {
        SearchRequest search = new SearchRequest("logs").allowPartialSearchResults(false)
            .scroll(new Scroll(TimeValue.timeValueMinutes(1)))
            .requestCache(true)
            .preference("_local");
        ShardSearchRequest r = new ShardSearchRequest(
            new OriginalIndices(new String[] { "logs", "logs-*" }, IndicesOptions.strictExpandOpenAndForbidClosed()),
            search,
            SHARD,
            3,
            new AliasFilter(QueryBuilders.termQuery("tenant", "a"), "logs-alias"),
            2.0f,
            1_735_000_000_123L,
            "remote1",
            new String[] { "r1", "r2" },
            new ShardSearchContextId("session-a", 9),
            TimeValue.timeValueSeconds(30)
        );
        r.setInboundNetworkTime(5);
        r.setOutboundNetworkTime(7);
        r.canReturnNullResponseIfMatchNoDocs(true);
        r.setBottomSortValues(
            new SearchSortValuesAndFormats(new Object[] { 42L, new BytesRef("x") }, new DocValueFormat[] { DocValueFormat.RAW, DocValueFormat.RAW })
        );
        r.setParentTask(PARENT);
        return r;
    }

    private static ShardSearchRequest withSource(SearchSourceBuilder source) {
        SearchRequest search = new SearchRequest("logs").source(source).allowPartialSearchResults(true);
        ShardSearchRequest r = new ShardSearchRequest(ORIGINAL, search, SHARD, 3, AliasFilter.EMPTY, 1.0f, 1_735_000_000_000L, null, new String[0]);
        r.setParentTask(PARENT);
        return r;
    }

    private static SearchShardTarget target() {
        return new SearchShardTarget("node-2", SHARD, null, ORIGINAL);
    }

    private static QuerySearchResult scoredResult(ShardSearchRequest request) {
        QuerySearchResult r = new QuerySearchResult(new ShardSearchContextId("session-a", 11), target(), request);
        r.topDocs(
            new TopDocsAndMaxScore(
                new TopDocs(new TotalHits(42, TotalHits.Relation.EQUAL_TO), new ScoreDoc[] { new ScoreDoc(3, 2.5f), new ScoreDoc(7, 1.25f) }),
                2.5f
            ),
            null
        );
        r.from(0).size(10).serviceTimeEWMA(1234).nodeQueueSize(3);
        return r;
    }

    private static SortField[] sortFields() {
        SortField ts = new SortField("ts", SortField.Type.LONG, true);
        ts.setMissingValue(Long.MIN_VALUE);
        SortField name = new SortField("name", SortField.Type.STRING, false);
        name.setMissingValue(SortField.STRING_LAST);
        return new SortField[] { ts, name };
    }

    private static SearchHits richHits() {
        Map<String, DocumentField> fields = new LinkedHashMap<>();
        fields.put("tags", new DocumentField("tags", List.of("a", "b")));
        Map<String, DocumentField> meta = new LinkedHashMap<>();
        meta.put("_routing", new DocumentField("_routing", List.of("r1")));
        SearchHit full = new SearchHit(3, "doc-3", fields, meta);
        full.score(2.5f);
        full.version(4);
        full.setSeqNo(17);
        full.setPrimaryTerm(2);
        full.sourceRef(new BytesArray("{\"user\":\"kimchy\"}".getBytes(StandardCharsets.UTF_8)));
        full.explanation(
            Explanation.match(2.5f, "sum of:", Explanation.match(1.5d, "weight", new Explanation[0]), Explanation.noMatch("no clause"))
        );
        Map<String, HighlightField> highlights = new LinkedHashMap<>();
        highlights.put("user", new HighlightField("user", new Text[] { new Text("<em>kimchy</em>") }));
        full.highlightFields(highlights);
        full.sortValues(new SearchSortValues(new Object[] { 10L, new BytesRef("abc") }, new DocValueFormat[] { DocValueFormat.RAW, DocValueFormat.RAW }));
        Map<String, Float> matched = new LinkedHashMap<>();
        matched.put("first", 1.0f);
        matched.put("second", Float.NaN);
        full.matchedQueriesWithScores(matched);
        full.shard(target());

        SearchHit nested = new SearchHit(5, "doc-5", new SearchHit.NestedIdentity("comments", 1, new SearchHit.NestedIdentity("replies", 0, null)), null, null);
        nested.score(1.0f);
        Map<String, SearchHits> inner = new LinkedHashMap<>();
        inner.put("comments", new SearchHits(new SearchHit[] { nested }, new TotalHits(1, TotalHits.Relation.EQUAL_TO), 1.0f));
        full.setInnerHits(inner);

        SearchHit plain = new SearchHit(7, "doc-7", null, null);
        plain.score(Float.NaN);
        return new SearchHits(
            new SearchHit[] { full, plain },
            new TotalHits(42, TotalHits.Relation.GREATER_THAN_OR_EQUAL_TO),
            2.5f,
            sortFields(),
            "user",
            new Object[] { new BytesRef("kimchy"), null }
        );
    }

    /** A source with every hit-shaping part a Rust node reads. */
    private static SearchSourceBuilder hitOptions() {
        HighlightBuilder highlight = new HighlightBuilder().preTags("<em>")
            .postTags("</em>")
            .fragmentSize(50)
            .highlighterType("unified")
            .fragmenter("span")
            .order(HighlightBuilder.Order.SCORE)
            .highlightFilter(true)
            .forceSource(false)
            .boundaryScannerType(HighlightBuilder.BoundaryScannerType.SENTENCE)
            .boundaryMaxScan(30)
            .boundaryChars(new char[] { '.', '!' })
            .boundaryScannerLocale("en-US")
            .phraseLimit(64)
            .requireFieldMatch(false)
            .maxAnalyzerOffset(1000)
            .encoder("html")
            .useExplicitFieldOrder(true);
        highlight.field(new HighlightBuilder.Field("title").numOfFragments(2).fragmentOffset(3).matchedFields("title", "title.raw"));
        highlight.field(new HighlightBuilder.Field("body").noMatchSize(80).highlightQuery(QueryBuilders.matchAllQuery()));
        return new SearchSourceBuilder().query(QueryBuilders.matchAllQuery())
            .docValueField("ts", "epoch_millis")
            .docValueField("n")
            .storedFields(List.of("a", "b"))
            .highlighter(highlight)
            .sort(SortBuilders.fieldSort("ts").order(SortOrder.DESC).missing("_first").sortMode(SortMode.MAX).unmappedType("long").setNumericType("date"))
            .sort(SortBuilders.scoreSort())
            .sort(SortBuilders.fieldSort("_doc"));
    }

    public static void main(String[] args) throws IOException {
        registry = new NamedWriteableRegistry(new SearchModule(Settings.EMPTY, List.of()).getNamedWriteables());
        out = new PrintWriter(Files.newBufferedWriter(Path.of(args[0]), StandardCharsets.UTF_8));

        // Requests.
        row("query_request_basic", basicRequest(), ShardSearchRequest::new);
        row("query_request_full", fullRequest(), ShardSearchRequest::new);
        row("can_match_request", withSource(new SearchSourceBuilder().size(0).query(QueryBuilders.matchAllQuery())), ShardSearchRequest::new);
        row("query_request_sort", withSource(new SearchSourceBuilder().sort("ts", SortOrder.DESC)), ShardSearchRequest::new);
        row("query_request_match", withSource(new SearchSourceBuilder().query(QueryBuilders.matchQuery("user", "kimchy"))), ShardSearchRequest::new);
        row("query_request_hit_options", withSource(hitOptions()), ShardSearchRequest::new);
        row(
            "query_request_stored_none",
            withSource(
                new SearchSourceBuilder().storedFields(StoredFieldsContext.fromList(List.of("_none_")))
                    .sort(SortBuilders.fieldSort("n").missing(5).order(SortOrder.ASC))
                    .sort(SortBuilders.fieldSort("d").missing(2.5d).sortMode(SortMode.MEDIAN))
            ),
            ShardSearchRequest::new
        );
        row(
            "query_request_script_sort",
            withSource(new SearchSourceBuilder().sort(SortBuilders.scriptSort(new Script("1"), ScriptSortBuilder.ScriptSortType.NUMBER))),
            ShardSearchRequest::new
        );
        row(
            "query_request_nested_sort",
            withSource(new SearchSourceBuilder().sort(SortBuilders.fieldSort("c.n").setNestedSort(new NestedSortBuilder("c")))),
            ShardSearchRequest::new
        );
        row(
            "query_request_highlight_options",
            withSource(new SearchSourceBuilder().highlighter(new HighlightBuilder().field("t").options(Map.of("k", "v")))),
            ShardSearchRequest::new
        );

        Map<Integer, Set<Integer>> rescore = new LinkedHashMap<>();
        rescore.put(0, new TreeSet<>(Arrays.asList(1, 2)));
        ShardFetchSearchRequest fetch = new ShardFetchSearchRequest(
            ORIGINAL,
            new ShardSearchContextId("session-a", 11),
            basicRequest(),
            List.of(4, 1, 9),
            new ScoreDoc(9, 1.5f),
            new RescoreDocIds(rescore),
            null
        );
        fetch.setParentTask(PARENT);
        row("fetch_request", fetch, ShardFetchSearchRequest::new);
        ShardFetchSearchRequest fetchFieldDoc = new ShardFetchSearchRequest(
            ORIGINAL,
            new ShardSearchContextId("session-a", 12),
            null,
            List.of(2),
            new FieldDoc(9, Float.NaN, new Object[] { 10L, new BytesRef("b"), null, 1.5d, new BigInteger("18446744073709551615") }),
            RescoreDocIds.EMPTY,
            null
        );
        row("fetch_request_field_doc", fetchFieldDoc, ShardFetchSearchRequest::new);
        row("fetch_scroll_request", new ShardFetchRequest(new ShardSearchContextId("session-b", 3), List.of(0, 5), null), ShardFetchRequest::new);
        row(
            "free_context_request",
            new SearchTransportService.SearchFreeContextRequest(ORIGINAL, new ShardSearchContextId("session-a", 11)),
            SearchTransportService.SearchFreeContextRequest::new
        );
        row(
            "free_context_scroll_request",
            new SearchTransportService.ScrollFreeContextRequest(new ShardSearchContextId("session-b", 3)),
            SearchTransportService.ScrollFreeContextRequest::new
        );

        // Responses.
        row("free_context_response_true", new SearchTransportService.SearchFreeContextResponse(true), SearchTransportService.SearchFreeContextResponse::new);
        row("free_context_response_false", new SearchTransportService.SearchFreeContextResponse(false), SearchTransportService.SearchFreeContextResponse::new);
        row("can_match_response", new SearchService.CanMatchResponse(true, null), SearchService.CanMatchResponse::new);
        row("can_match_response_min_max", new SearchService.CanMatchResponse(false, new MinAndMax<>(1L, 99L)), SearchService.CanMatchResponse::new);

        row("query_result_scores", scoredResult(basicRequest()), QuerySearchResult::new);
        row("query_result_null", QuerySearchResult.nullInstance(), QuerySearchResult::new);

        QuerySearchResult sorted = new QuerySearchResult(new ShardSearchContextId("session-a", 11), target(), null);
        FieldDoc[] docs = new FieldDoc[] {
            new FieldDoc(1, Float.NaN, new Object[] { 10L, new BytesRef("abc") }),
            new FieldDoc(4, Float.NaN, new Object[] { 9L, null }) };
        sorted.topDocs(
            new TopDocsAndMaxScore(new TopFieldDocs(new TotalHits(5, TotalHits.Relation.GREATER_THAN_OR_EQUAL_TO), docs, sortFields()), Float.NaN),
            new DocValueFormat[] { DocValueFormat.RAW, DocValueFormat.RAW }
        );
        sorted.from(5).size(2);
        sorted.searchTimedOut(true);
        sorted.terminatedEarly(true);
        Map<Integer, Set<Integer>> ids = new LinkedHashMap<>();
        ids.put(1, new TreeSet<>(Arrays.asList(3)));
        sorted.setRescoreDocIds(new RescoreDocIds(ids));
        row("query_result_sorted", sorted, QuerySearchResult::new);

        QuerySearchResult collapsed = new QuerySearchResult(new ShardSearchContextId("session-a", 11), target(), null);
        SortField[] collapseSort = new SortField[] { new SortField("user", SortField.Type.STRING) };
        collapsed.topDocs(
            new TopDocsAndMaxScore(
                new CollapseTopFieldDocs(
                    "user",
                    new TotalHits(2, TotalHits.Relation.EQUAL_TO),
                    new ScoreDoc[] { new FieldDoc(0, 1.0f, new Object[] { new BytesRef("a") }), new FieldDoc(2, 0.5f, new Object[] { new BytesRef("b") }) },
                    collapseSort,
                    new Object[] { new BytesRef("a"), new BytesRef("b") }
                ),
                1.0f
            ),
            new DocValueFormat[] { DocValueFormat.RAW }
        );
        row("query_result_collapse", collapsed, QuerySearchResult::new);

        QuerySearchResult withAggs = scoredResult(null);
        withAggs.aggregations(InternalAggregations.from(List.<InternalAggregation>of(new InternalMax("m", 5.0, DocValueFormat.RAW, null))));
        row("query_result_aggs", withAggs, QuerySearchResult::new);

        FetchSearchResult fetched = new FetchSearchResult(new ShardSearchContextId("session-a", 11), target());
        fetched.hits(richHits());
        row("fetch_result", fetched, FetchSearchResult::new);
        FetchSearchResult empty = new FetchSearchResult(new ShardSearchContextId("session-a", 12), target());
        empty.hits(new SearchHits(new SearchHit[0], null, Float.NaN));
        row("fetch_result_empty", empty, FetchSearchResult::new);

        FetchSearchResult one = new FetchSearchResult(new ShardSearchContextId("session-a", 11), target());
        SearchHit only = new SearchHit(3, "doc-3", null, null);
        only.score(2.5f);
        only.sourceRef(new BytesArray("{}".getBytes(StandardCharsets.UTF_8)));
        one.hits(new SearchHits(new SearchHit[] { only }, new TotalHits(1, TotalHits.Relation.EQUAL_TO), 2.5f));
        row("query_fetch_result", new QueryFetchSearchResult(scoredResult(basicRequest()), one), QueryFetchSearchResult::new);

        out.close();
    }
}
