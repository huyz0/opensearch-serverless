package org.opensearch.search.aggregations.bucket.range;

import org.opensearch.common.geo.GeoDistance;
import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.unit.DistanceUnit;
import org.opensearch.search.DocValueFormat;
import org.opensearch.search.aggregations.AggregatorFactories;
import org.opensearch.search.aggregations.InternalAggregation;
import org.opensearch.search.aggregations.InternalAggregations;

import java.util.HexFormat;
import java.util.List;

/**
 * Writes the bytes OpenSearch 3.10.0 puts on the wire for a forwarded {@code geo_distance} aggregation (the
 * builder and the shard's {@code InternalGeoDistance}), one {@code name hex} line each. Compiled as
 * {@code RangeRecordings.java} is:
 * {@code java org.opensearch.search.aggregations.bucket.range.GeoDistanceRecordings > java-geo-distance-3.10.0.txt}.
 * Not compiled or run yet (the 3.10.0 jars could not be fetched). The expectations in {@code crates/transport/tests/search_shard_geo_distance.rs} were written from the Java source
 * and are to be replaced by this recording.
 */
public final class GeoDistanceRecordings {
    static void line(String name, BytesStreamOutput out) {
        System.out.println(name + " " + HexFormat.of().formatHex(java.util.Arrays.copyOf(out.bytes().toBytesRef().bytes, out.size())));
    }

    public static void main(String[] a) throws Exception {
        BytesStreamOutput req = new BytesStreamOutput();
        new AggregatorFactories.Builder().addAggregator(
            new GeoDistanceAggregationBuilder("g", new org.opensearch.common.geo.GeoPoint(52.5, 13.25))
                .field("loc")
                .unit(DistanceUnit.KILOMETERS)
                .distanceType(GeoDistance.ARC)
                .keyed(true)
                .addUnboundedTo("near", 50)
                .addUnboundedFrom(50)
        ).writeTo(req);
        line("request.geo_distance", req);

        BytesStreamOutput resp = new BytesStreamOutput();
        InternalAggregation agg = new InternalGeoDistance("g", List.of(
            new InternalGeoDistance.Bucket("near", Double.NEGATIVE_INFINITY, 50, 3, InternalAggregations.EMPTY, false, DocValueFormat.RAW)),
            DocValueFormat.RAW, false, null);
        InternalAggregations.from(List.of(agg)).writeTo(resp);
        line("response.geo_distance", resp);
    }
}
