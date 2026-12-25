import org.apache.lucene.search.FieldDoc;
import org.apache.lucene.search.ScoreDoc;
import org.apache.lucene.search.SortField;
import org.apache.lucene.search.TopDocs;
import org.apache.lucene.search.TopFieldDocs;
import org.apache.lucene.search.TotalHits;
import org.apache.lucene.util.BytesRef;
import org.opensearch.common.Rounding;
import org.opensearch.common.geo.GeoPoint;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.lucene.search.TopDocsAndMaxScore;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.unit.TimeValue;
import org.opensearch.common.util.BigArrays;
import org.opensearch.core.common.bytes.BytesArray;
import org.opensearch.core.common.io.stream.NamedWriteableAwareStreamInput;
import org.opensearch.core.common.io.stream.NamedWriteableRegistry;
import org.opensearch.core.common.io.stream.StreamInput;
import org.opensearch.index.mapper.DateFieldMapper;
import org.opensearch.search.DocValueFormat;
import org.opensearch.search.SearchHit;
import org.opensearch.search.SearchHits;
import org.opensearch.search.SearchModule;
import org.opensearch.search.SearchSortValues;
import org.opensearch.search.aggregations.BucketOrder;
import org.opensearch.search.aggregations.InternalAggregation;
import org.opensearch.search.aggregations.InternalAggregations;
import org.opensearch.search.aggregations.bucket.missing.MissingOrder;
import org.opensearch.search.aggregations.bucket.terms.TermsAggregator;
import org.opensearch.search.aggregations.metrics.HyperLogLogPlusPlus;
import org.opensearch.search.aggregations.metrics.InternalTopHits;
import org.opensearch.search.aggregations.metrics.TDigestState;

import java.lang.reflect.Constructor;
import java.math.BigInteger;
import java.time.ZoneId;
import java.time.ZoneOffset;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Writes the bytes OpenSearch 3.10.0's own classes put on the wire for {@code InternalAggregations}, one
 * {@code name hex} line each, for the stock shard wire's aggregation results
 * ({@code crates/stock-wire/src/aggs}). Each recording is also read back through a registry of
 * {@code SearchModule}'s named writeables plus the geo module's {@code geo_bounds}, and rewritten to the
 * same bytes. Many constructors are package-private, so results are built by reflection.
 *
 * <p>Compiled and run against the 3.10.0 jars from Maven Central ({@code opensearch}, {@code -core},
 * {@code -common}, {@code -x-content}, {@code -geo}, {@code -compress}, {@code -telemetry},
 * {@code -task-commons}, {@code -secure-sm}, the {@code geo} module), {@code lucene-core},
 * {@code -queries}, {@code -sandbox}, {@code -join}, {@code -highlighter}, {@code -memory}, {@code -suggest}, {@code -grouping}, {@code -misc}, {@code -analysis-common}, {@code -spatial3d}, {@code -spatial-extras}, {@code -queryparser}, {@code -backward-codecs} 10.6.0, {@code t-digest} 3.3, jackson 2.22.3,
 * snakeyaml 2.7, log4j-api 2.25.5, joda-time 2.12.7:
 * {@code java -cp 'jars/*:.' AggsWireRecordings > crates/stock-wire/tests/fixtures/aggs-3.10.0.txt}.
 */
public final class AggsWireRecordings {
    static final String P = "org.opensearch.search.aggregations.";
    static NamedWriteableRegistry registry;

    static Object make(String cls, Object... args) throws Exception {
        Class<?> c = Class.forName(cls.startsWith("org.") ? cls : P + cls);
        for (Constructor<?> k : c.getDeclaredConstructors()) {
            Class<?>[] ts = k.getParameterTypes();
            if (ts.length != args.length) continue;
            boolean ok = true;
            for (int i = 0; i < ts.length && ok; i++) {
                ok = args[i] == null ? !ts[i].isPrimitive() : wrap(ts[i]).isInstance(args[i]);
            }
            if (ok) {
                k.setAccessible(true);
                return k.newInstance(args);
            }
        }
        throw new IllegalArgumentException("no constructor of " + cls + " for " + Arrays.toString(args));
    }

    static Class<?> wrap(Class<?> t) {
        if (!t.isPrimitive()) return t;
        if (t == int.class) return Integer.class;
        if (t == long.class) return Long.class;
        if (t == double.class) return Double.class;
        if (t == boolean.class) return Boolean.class;
        throw new IllegalArgumentException(t.toString());
    }

    static InternalAggregations aggs(Object... results) {
        List<InternalAggregation> l = new ArrayList<>();
        for (Object r : results) l.add((InternalAggregation) r);
        return InternalAggregations.from(l);
    }

    static void line(String name, InternalAggregations aggs) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        aggs.writeTo(out);
        byte[] bytes = Arrays.copyOf(out.bytes().toBytesRef().bytes, out.size());
        StreamInput in = new NamedWriteableAwareStreamInput(StreamInput.wrap(bytes), registry);
        InternalAggregations back = InternalAggregations.readFrom(in);
        if (in.available() != 0) throw new IllegalStateException(name + ": bytes left after reading");
        BytesStreamOutput again = new BytesStreamOutput();
        back.writeTo(again);
        if (!Arrays.equals(bytes, Arrays.copyOf(again.bytes().toBytesRef().bytes, again.size()))) {
            throw new IllegalStateException(name + ": Java does not rewrite its own bytes");
        }
        System.out.println(name + " " + HexFormat.of().formatHex(bytes));
    }

    static TDigestState digest(double... values) {
        TDigestState d = new TDigestState(100);
        for (double v : values) d.add(v);
        return d;
    }

    static TermsAggregator.BucketCountThresholds thresholds(long minDocCount, int size) {
        return new TermsAggregator.BucketCountThresholds(minDocCount, 0, size, 25);
    }

    public static void main(String[] a) throws Exception {
        List<NamedWriteableRegistry.Entry> entries = new ArrayList<>(new SearchModule(Settings.EMPTY, List.of()).getNamedWriteables());
        entries.add(new NamedWriteableRegistry.Entry(InternalAggregation.class, "geo_bounds",
            org.opensearch.geo.search.aggregations.metrics.InternalGeoBounds::new));
        registry = new NamedWriteableRegistry(entries);

        DocValueFormat raw = DocValueFormat.RAW;
        DocValueFormat date = new DocValueFormat.DateTime(DateFieldMapper.DEFAULT_DATE_TIME_FORMATTER, ZoneOffset.UTC,
            DateFieldMapper.Resolution.MILLISECONDS);
        DocValueFormat decimal = new DocValueFormat.Decimal("0.00");
        Map<String, Object> meta = new LinkedHashMap<>();
        meta.put("color", "blue");
        meta.put("rank", 3);
        InternalAggregations none = InternalAggregations.EMPTY;

        // Metrics.
        line("empty", none);
        line("min.meta", aggs(make("metrics.InternalMin", "lo", 1.5, raw, meta)));
        line("max.empty", aggs(make("metrics.InternalMax", "hi", Double.NEGATIVE_INFINITY, raw, null)));
        line("sum.decimal", aggs(make("metrics.InternalSum", "s", 12.25, decimal, null)));
        line("avg.date", aggs(make("metrics.InternalAvg", "av", 3.0e12, 2L, date, null)));
        line("value_count", aggs(make("metrics.InternalValueCount", "c", 300L, null)));
        line("stats", aggs(make("metrics.InternalStats", "st", 3L, 1.0, 5.0, 9.0, raw, null)));
        line("extended_stats", aggs(make("metrics.InternalExtendedStats", "es", 3L, 9.0, 1.0, 5.0, 35.0, 2.0, raw, null)));
        line("weighted_avg", aggs(make("metrics.InternalWeightedAvg", "wa", 10.0, 4.0, raw, null)));
        line("median_absolute_deviation", aggs(make("metrics.InternalMedianAbsoluteDeviation", "mad", null, raw, digest(1, 2, 3, 4, 100))));
        line("percentiles", aggs(make("metrics.InternalTDigestPercentiles", "p", new double[] { 50, 99 }, digest(1, 2, 3, 4, 5, 6, 7, 8, 9, 10), true, raw, null)));
        line("percentile_ranks", aggs(make("metrics.InternalTDigestPercentileRanks", "pr", new double[] { 3 }, digest(1, 2, 3, 4, 5), false, raw, null)));
        HyperLogLogPlusPlus linear = new HyperLogLogPlusPlus(14, BigArrays.NON_RECYCLING_INSTANCE, 1);
        for (long h : new long[] { 1L, 77L, 1L << 40 }) linear.collect(0, h);
        HyperLogLogPlusPlus registers = new HyperLogLogPlusPlus(4, BigArrays.NON_RECYCLING_INSTANCE, 1);
        for (long h = 1; h < 200; h++) registers.collect(0, h * 0x9E3779B97F4A7C15L);
        line("cardinality.linear", aggs(make("metrics.InternalCardinality", "card", linear, null)));
        line("cardinality.registers", aggs(make("metrics.InternalCardinality", "card", registers, null)));
        line("cardinality.empty", aggs(make("metrics.InternalCardinality", "card", null, null)));
        line("geo_centroid", aggs(make("metrics.InternalGeoCentroid", "gc", new GeoPoint(48.85, 2.35), 2L, null),
            make("metrics.InternalGeoCentroid", "none", null, 0L, null)));
        line("geo_bounds", aggs(new org.opensearch.geo.search.aggregations.metrics.InternalGeoBounds("gb", 49.0, 48.0, 2.0, 3.0,
            Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY, true, null)));

        // Single buckets.
        InternalAggregations sub = aggs(make("metrics.InternalMax", "m", 4.0, raw, null));
        line("single_buckets", aggs(
            make("bucket.filter.InternalFilter", "f", 5L, sub, null),
            make("bucket.global.InternalGlobal", "g", 9L, none, null),
            make("bucket.missing.InternalMissing", "miss", 1L, none, null),
            make("bucket.nested.InternalNested", "n", 7L, sub, null),
            make("bucket.nested.InternalReverseNested", "rn", 3L, none, null),
            make("bucket.sampler.InternalSampler", "smp", 4L, sub, null),
            make("bucket.sampler.UnmappedSampler", "usmp", null)));
        List<Object> fbuckets = List.of(
            make("bucket.filter.InternalFilters$InternalBucket", "errors", 2L, sub, true),
            make("bucket.filter.InternalFilters$InternalBucket", "warnings", 0L, none, true));
        line("filters.keyed", aggs(make("bucket.filter.InternalFilters", "fs", fbuckets, true, null)));
        line("filters.anonymous", aggs(make("bucket.filter.InternalFilters", "fs", List.of(
            make("bucket.filter.InternalFilters$InternalBucket", null, 3L, none, false)), false, null)));

        // Terms.
        BucketOrder byMax = BucketOrder.aggregation("m", false);
        BucketOrder compound = BucketOrder.compound(byMax, BucketOrder.key(true));
        line("sterms", aggs(make("bucket.terms.StringTerms", "tags", BucketOrder.count(false), compound, null, raw, 25, true, 4L,
            List.of(make("bucket.terms.StringTerms$Bucket", new BytesRef("red"), 5L, sub, true, 1L, raw),
                make("bucket.terms.StringTerms$Bucket", new BytesRef("blé"), 2L, none, true, 0L, raw)),
            3L, thresholds(1, 10))));
        line("lterms", aggs(make("bucket.terms.LongTerms", "years", BucketOrder.key(true), BucketOrder.key(true), null, date, Integer.MAX_VALUE, false, 0L,
            List.of(make("bucket.terms.LongTerms$Bucket", 1700000000000L, 5L, none, false, 0L, date),
                make("bucket.terms.LongTerms$Bucket", -3L, 1L, none, false, 0L, date)),
            0L, thresholds(1, Integer.MAX_VALUE))));
        line("dterms", aggs(make("bucket.terms.DoubleTerms", "prices", BucketOrder.count(false), BucketOrder.count(true), null, raw, 25, false, 0L,
            List.of(make("bucket.terms.DoubleTerms$Bucket", 9.99, 3L, none, false, 0L, raw)), 0L, thresholds(0, 10))));
        line("ulterms", aggs(make("bucket.terms.UnsignedLongTerms", "big", BucketOrder.count(false), BucketOrder.count(false), null,
            DocValueFormat.UNSIGNED_LONG, 25, false, 0L,
            List.of(make("bucket.terms.UnsignedLongTerms$Bucket", new BigInteger("18446744073709551615"), 1L, none, false, 0L,
                DocValueFormat.UNSIGNED_LONG)), 0L, thresholds(1, 10))));
        line("umterms", aggs(make("bucket.terms.UnmappedTerms", "nothing", BucketOrder.count(false), thresholds(1, 10), meta)));

        // Histograms.
        Object histoEmpty = make("bucket.histogram.InternalHistogram$EmptyBucketInfo", 10.0, 0.5, 0.0, 100.0, sub);
        line("histogram.empty_buckets", aggs(make("bucket.histogram.InternalHistogram", "h",
            List.of(make("bucket.histogram.InternalHistogram$Bucket", 0.5, 2L, false, raw, sub),
                make("bucket.histogram.InternalHistogram$Bucket", 10.5, 0L, false, raw, sub)),
            BucketOrder.key(true), 0L, histoEmpty, raw, false, null)));
        line("histogram.min1", aggs(make("bucket.histogram.InternalHistogram", "h",
            List.of(make("bucket.histogram.InternalHistogram$Bucket", 3.0, 1L, true, raw, none)),
            BucketOrder.count(false), 1L, null, raw, true, null)));
        Rounding day = Rounding.builder(Rounding.DateTimeUnit.DAY_OF_MONTH).timeZone(ZoneOffset.UTC).build();
        Rounding hours = Rounding.builder(TimeValue.timeValueHours(3)).timeZone(ZoneId.of("Europe/Paris")).build();
        Rounding shifted = Rounding.builder(Rounding.DateTimeUnit.MONTH_OF_YEAR).timeZone(ZoneOffset.UTC).offset(3600000L).build();
        Object bounds = make("bucket.histogram.LongBounds", 1700000000000L, null, "2023-11-14", null);
        int i = 0;
        for (Object[] info : new Object[][] {
            { make("bucket.histogram.InternalDateHistogram$EmptyBucketInfo", day, sub, bounds) },
            { make("bucket.histogram.InternalDateHistogram$EmptyBucketInfo", hours, none) },
            { make("bucket.histogram.InternalDateHistogram$EmptyBucketInfo", shifted, none) } }) {
            line("date_histogram.empty_buckets." + (i++), aggs(make("bucket.histogram.InternalDateHistogram", "dh",
                List.of(make("bucket.histogram.InternalDateHistogram$Bucket", 1700000000000L, 4L, false, date, none)),
                BucketOrder.key(true), 0L, 3600000L, info[0], date, false, null)));
        }
        line("date_histogram.min1", aggs(make("bucket.histogram.InternalDateHistogram", "dh",
            List.of(make("bucket.histogram.InternalDateHistogram$Bucket", 1700000000000L, 4L, true, date, sub)),
            BucketOrder.count(false), 1L, 0L, null, date, true, meta)));

        // Ranges.
        line("range", aggs(make("bucket.range.InternalRange", "r", List.of(
            make("bucket.range.InternalRange$Bucket", "*-10.0", Double.NEGATIVE_INFINITY, 10.0, 3L, sub, false, raw),
            make("bucket.range.InternalRange$Bucket", "10.0-*", 10.0, Double.POSITIVE_INFINITY, 0L, none, false, raw)), raw, false, null)));
        line("date_range", aggs(make("bucket.range.InternalDateRange", "dr", List.of(
            make("bucket.range.InternalDateRange$Bucket", "recent", 1.7e12, Double.POSITIVE_INFINITY, 4L, none, true, date)), date, true, null)));
        line("geo_distance", aggs(make("bucket.range.InternalGeoDistance", "gd", List.of(
            make("bucket.range.InternalGeoDistance$Bucket", "near", 0.0, 100.0, 2L, none, false)), false, null)));

        // Composite.
        List<String> names = List.of("tag", "year");
        List<DocValueFormat> formats = List.of(raw, date);
        int[] muls = { 1, -1 };
        MissingOrder[] missing = { MissingOrder.DEFAULT, MissingOrder.LAST };
        Object k1 = make("bucket.composite.CompositeKey", (Object) new Comparable<?>[] { new BytesRef("red"), 1700000000000L });
        Object k2 = make("bucket.composite.CompositeKey", (Object) new Comparable<?>[] { null, 1600000000000L });
        line("composite", aggs(make("bucket.composite.InternalComposite", "comp", 2, names, formats, List.of(
            make("bucket.composite.InternalComposite$InternalBucket", names, formats, k1, muls, missing, 3L, sub),
            make("bucket.composite.InternalComposite$InternalBucket", names, formats, k2, muls, missing, 1L, none)),
            k2, muls, missing, false, null)));
        line("composite.last_page", aggs(make("bucket.composite.InternalComposite", "comp", 10, List.of("n"), List.of(raw), List.of(),
            null, new int[] { 1 }, new MissingOrder[] { MissingOrder.FIRST }, true, null)));

        // top_hits: by score with sources, and by a field sort with sort values.
        SearchHit h1 = new SearchHit(3, "doc-3", null, null);
        h1.score(2.5f);
        h1.sourceRef(new BytesArray("{\"user\":\"kimchy\"}"));
        SearchHit h2 = new SearchHit(7, "doc-7", null, null);
        h2.score(1.25f);
        InternalTopHits byScore = new InternalTopHits("top", 0, 2,
            new TopDocsAndMaxScore(new TopDocs(new TotalHits(5, TotalHits.Relation.EQUAL_TO),
                new ScoreDoc[] { new ScoreDoc(3, 2.5f), new ScoreDoc(7, 1.25f) }), 2.5f),
            new SearchHits(new SearchHit[] { h1, h2 }, new TotalHits(5, TotalHits.Relation.EQUAL_TO), 2.5f), meta);
        line("top_hits.score", aggs(byScore));
        SortField[] sort = { new SortField("ts", SortField.Type.LONG, true) };
        SearchHit s1 = new SearchHit(4, "doc-4", null, null);
        s1.score(Float.NaN);
        s1.sortValues(new SearchSortValues(new Object[] { 10L }, new DocValueFormat[] { raw }));
        InternalTopHits bySort = new InternalTopHits("latest", 1, 1,
            new TopDocsAndMaxScore(new TopFieldDocs(new TotalHits(9, TotalHits.Relation.GREATER_THAN_OR_EQUAL_TO),
                new FieldDoc[] { new FieldDoc(4, Float.NaN, new Object[] { 10L }) }, sort), Float.NaN),
            new SearchHits(new SearchHit[] { s1 }, new TotalHits(9, TotalHits.Relation.GREATER_THAN_OR_EQUAL_TO), Float.NaN, sort, null, null),
            null);
        line("top_hits.sort", aggs(make("bucket.terms.StringTerms", "tags", BucketOrder.count(false), BucketOrder.count(false), null, raw, 25, false, 0L,
            List.of(make("bucket.terms.StringTerms$Bucket", new BytesRef("red"), 1L, aggs(bySort), false, 0L, raw)), 0L, thresholds(1, 10))));

        // Nesting: terms > date_histogram > filter > avg.
        InternalAggregations leaf = aggs(make("bucket.filter.InternalFilter", "f", 2L,
            aggs(make("metrics.InternalAvg", "av", 6.0, 2L, raw, null)), null));
        InternalAggregations hist = aggs(make("bucket.histogram.InternalDateHistogram", "dh",
            List.of(make("bucket.histogram.InternalDateHistogram$Bucket", 1700000000000L, 2L, false, date, leaf)),
            BucketOrder.key(true), 1L, 0L, null, date, false, null));
        line("nested.three_levels", aggs(make("bucket.terms.StringTerms", "tags", BucketOrder.count(false), BucketOrder.count(false), null, raw, 25, false, 0L,
            List.of(make("bucket.terms.StringTerms$Bucket", new BytesRef("red"), 2L, hist, false, 0L, raw)), 0L, thresholds(1, 10)),
            make("metrics.InternalValueCount", "c", 2L, null)));
    }
}
