package org.opensearch.search.aggregations.bucket.histogram;

import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.search.DocValueFormat;
import org.opensearch.search.aggregations.AggregationBuilders;
import org.opensearch.search.aggregations.AggregatorFactories;
import org.opensearch.search.aggregations.BucketOrder;
import org.opensearch.search.aggregations.InternalAggregation;
import org.opensearch.search.aggregations.InternalAggregations;
import org.opensearch.search.aggregations.metrics.InternalMax;

import java.util.HexFormat;
import java.util.List;

/**
 * Writes the bytes OpenSearch 3.10.0 puts on the wire for numeric {@code histogram} aggregations in a
 * shard search (the builders: default, with an offset, a minimum count, an order, keyed, extended and
 * hard bounds with one or both ends, and with a sub-aggregation; and the shard's {@code InternalHistogram}
 * with and without a sub-aggregation, with extended bounds, with a minimum count of 1, empty, and over a
 * date field's format), one {@code name hex} line each. Compiled against the jars of the 3.10.0
 * distribution's {@code lib/}:
 * {@code java org.opensearch.search.aggregations.bucket.histogram.HistoRecordings > java-histogram-3.10.0.txt}.
 */
public final class HistoRecordings {
    static void line(String name, BytesStreamOutput out) {
        System.out.println(name + " " + HexFormat.of().formatHex(java.util.Arrays.copyOf(out.bytes().toBytesRef().bytes, out.size())));
    }

    static void answer(String name, InternalAggregation agg) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        InternalAggregations.from(List.of(agg)).writeTo(out);
        line(name, out);
    }

    public static void main(String[] a) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        new AggregatorFactories.Builder().addAggregator(AggregationBuilders.histogram("h").field("n").interval(10))
            .addAggregator(
                AggregationBuilders.histogram("o").field("n").interval(2.5).offset(1.25).minDocCount(2).order(BucketOrder.count(false)).keyed(true)
            )
            .writeTo(out);
        line("request.histogram", out);

        out = new BytesStreamOutput();
        new AggregatorFactories.Builder().addAggregator(
            AggregationBuilders.histogram("b").field("n").interval(5).extendedBounds(-10, 50).hardBounds(new DoubleBounds(0.0, null))
        ).addAggregator(AggregationBuilders.histogram("c").field("n").interval(5).extendedBounds(new DoubleBounds(null, 40.0))).writeTo(out);
        line("request.histogram_bounds", out);

        out = new BytesStreamOutput();
        new AggregatorFactories.Builder().addAggregator(
            AggregationBuilders.histogram("h").field("n").interval(10).subAggregation(AggregationBuilders.max("m").field("v"))
        ).writeTo(out);
        line("request.histogram_subs", out);

        out = new BytesStreamOutput();
        new AggregatorFactories.Builder().addAggregator(
            AggregationBuilders.histogram("h").field("n").interval(10).order(BucketOrder.compound(BucketOrder.count(true), BucketOrder.key(false)))
        ).writeTo(out);
        line("request.histogram_compound", out);

        DocValueFormat raw = DocValueFormat.RAW;
        InternalAggregations subs = InternalAggregations.from(List.of(new InternalMax("m", 4.0, raw, null)));
        InternalAggregations emptySubs = InternalAggregations.from(List.of(new InternalMax("m", Double.NEGATIVE_INFINITY, raw, null)));
        for (boolean withSubs : new boolean[] { false, true }) {
            String sfx = withSubs ? "_subs" : "";
            InternalHistogram.Bucket b1 = new InternalHistogram.Bucket(0.0, 3, false, raw, withSubs ? subs : InternalAggregations.EMPTY);
            InternalHistogram.Bucket b2 = new InternalHistogram.Bucket(20.0, 1, false, raw, withSubs ? subs : InternalAggregations.EMPTY);
            answer(
                "response.histogram" + sfx,
                new InternalHistogram(
                    "h",
                    List.of(b1, b2),
                    BucketOrder.key(true),
                    0,
                    new InternalHistogram.EmptyBucketInfo(
                        10,
                        0,
                        Double.POSITIVE_INFINITY,
                        Double.NEGATIVE_INFINITY,
                        withSubs ? emptySubs : InternalAggregations.EMPTY
                    ),
                    raw,
                    false,
                    null
                )
            );
        }
        InternalHistogram.Bucket c1 = new InternalHistogram.Bucket(3.75, 2, true, raw, InternalAggregations.EMPTY);
        answer(
            "response.histogram_min2",
            new InternalHistogram("o", List.of(c1), BucketOrder.count(false), 2, null, raw, true, null)
        );
        answer(
            "response.histogram_bounds",
            new InternalHistogram(
                "b",
                List.of(),
                BucketOrder.key(true),
                0,
                new InternalHistogram.EmptyBucketInfo(5, 0, -10, 50, InternalAggregations.EMPTY),
                raw,
                false,
                null
            )
        );
        DocValueFormat date = new DocValueFormat.DateTime(
            org.opensearch.index.mapper.DateFieldMapper.DEFAULT_DATE_TIME_FORMATTER,
            java.time.ZoneOffset.UTC,
            org.opensearch.index.mapper.DateFieldMapper.Resolution.MILLISECONDS
        );
        InternalHistogram.Bucket d1 = new InternalHistogram.Bucket(86400000.0, 1, false, date, InternalAggregations.EMPTY);
        answer(
            "response.histogram_date",
            new InternalHistogram("d", List.of(d1), BucketOrder.key(true), 1, null, date, false, null)
        );
    }
}
