import com.tdunning.math.stats.Centroid;
import com.tdunning.math.stats.MergingDigest;

import java.util.ArrayList;
import java.util.List;

/**
 * Prints what OpenSearch 3.10.0 writes for a {@code median_absolute_deviation} over each value set, one {@code name json}
 * line each, and the message of each builder refusal.
 *
 * <p>At 3.10.0 {@code TDigestState} is a t-digest 3.3 {@code MergingDigest} whose {@code compression()} is the one asked
 * for. The methods below are copied from server/src/main/java/org/opensearch/search/aggregations/metrics/ at 3.10.0:
 * {@code InternalMedianAbsoluteDeviation.computeMedianAbsoluteDeviation}, its {@code reduce} and {@code doXContentBody}
 * (a double field is written as {@code Double.toString} writes it), and the message of
 * {@code MedianAbsoluteDeviationAggregationBuilder.compression}. Only t-digest is needed:
 * {@code javac -cp t-digest-3.3.jar MadRecordings.java && java -cp t-digest-3.3.jar:. MadRecordings > java-mad-3.10.0.txt}.
 */
public final class MadRecordings {
    /** {@code TDigestState}: a {@code MergingDigest} that answers the compression it was made with. */
    static final class TDigestState extends MergingDigest {
        private final double compression;

        TDigestState(double compression) {
            super(compression);
            this.compression = compression;
        }

        @Override
        public double compression() {
            return compression;
        }
    }

    /** {@code InternalMedianAbsoluteDeviation.computeMedianAbsoluteDeviation}. */
    static double computeMedianAbsoluteDeviation(TDigestState valuesSketch) {
        if (valuesSketch.size() == 0) {
            return Double.NaN;
        } else {
            final double approximateMedian = valuesSketch.quantile(0.5);
            final TDigestState approximatedDeviationsSketch = new TDigestState(valuesSketch.compression());
            for (Centroid centroid : valuesSketch.centroids()) {
                final double deviation = Math.abs(approximateMedian - centroid.mean());
                for (int i = 0; i < centroid.count(); i++) {
                    approximatedDeviationsSketch.add(deviation);
                }
            }
            return approximatedDeviationsSketch.quantile(0.5);
        }
    }

    /** The constructor computes the value, which compresses the digest; {@code doXContentBody} writes it. */
    static String body(TDigestState valuesSketch) {
        final double mad = computeMedianAbsoluteDeviation(valuesSketch);
        return valuesSketch.size() > 0 ? "{\"m\":{\"value\":" + mad + "}}" : "{\"m\":{\"value\":null}}";
    }

    static TDigestState digest(double compression, double[] values) {
        TDigestState digest = new TDigestState(compression);
        for (double v : values) {
            digest.add(v);
        }
        return digest;
    }

    static void run(String name, double compression, double[] values) {
        System.out.println(name + " " + body(digest(compression, values)));
    }

    /** A search: each shard's result made (computing its value), then {@code reduce} into one of the first's compression. */
    static void reduced(String name, double compression, double[][] shards) {
        List<TDigestState> parts = new ArrayList<>();
        for (double[] values : shards) {
            TDigestState shard = digest(compression, values);
            computeMedianAbsoluteDeviation(shard);
            parts.add(shard);
        }
        final TDigestState valueMerged = new TDigestState(parts.get(0).compression());
        for (TDigestState part : parts) {
            valueMerged.add(part);
        }
        System.out.println(name + " " + body(valueMerged));
    }

    /** A deterministic spread of {@code n} values: a linear congruential sequence over [0, 1000). */
    static double[] spread(int n, long seed) {
        double[] values = new double[n];
        long s = seed;
        for (int i = 0; i < n; i++) {
            s = (s * 6364136223846793005L + 1442695040888963407L);
            values[i] = (double) ((s >>> 33) % 100000) / 100.0;
        }
        return values;
    }

    /** {@code MedianAbsoluteDeviationAggregationBuilder.compression}'s refusal. */
    static void refused(String name, double compression) {
        if (compression <= 0d) {
            System.out.println(name + " [compression] must be greater than 0. Found [" + compression + "] in [m]");
        }
    }

    public static void main(String[] args) {
        run("empty", 1000, new double[0]);
        run("one", 1000, new double[] {7.5});
        run("ten", 1000, new double[] {1, 2, 3, 4, 5, 6, 7, 8, 9, 10});
        run("skewed", 1000, new double[] {1, 1, 2, 2, 4, 6, 9});
        run("negative", 1000, new double[] {-5, -1, 0, 0.5, 3, 100});
        run("spread.1000", 1000, spread(1000, 1));
        run("spread.20000", 1000, spread(20000, 2));
        run("spread.20000.c100", 100, spread(20000, 2));
        run("spread.5000.c1", 1, spread(5000, 3));
        run("date", 1000, new double[] {1577836800000.0, 1577923200000.0, 1578268800000.0});
        reduced("ten.reduced", 1000, new double[][] {{1, 2, 3, 4, 5, 6, 7, 8, 9, 10}});
        reduced("spread.20000.reduced", 1000, new double[][] {spread(20000, 2)});
        reduced("spread.20000.c100.reduced", 100, new double[][] {spread(20000, 2)});
        reduced("spread.5000.c1.reduced", 1, new double[][] {spread(5000, 3)});
        reduced("reduced", 1000, new double[][] {spread(3000, 4), new double[0], spread(5000, 5)});
        reduced("reduced.empty", 1000, new double[][] {new double[0], new double[0]});
        refused("fail.compression", 0);
        refused("fail.compression_negative", -2.5);
    }
}
