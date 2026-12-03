package org.opensearch.search.aggregations.pipeline;

/**
 * Prints the body OpenSearch writes for {@code percentiles_bucket} and {@code extended_stats_bucket} over the same
 * {@code terms} aggregation {@link PipelineRecordings} reads, one {@code name type json} line each, and the message of
 * each builder refusal. Compiled in the pipeline package beside {@link PipelineRecordings}, against the 3.3.0 distribution's lib/ (these classes read the same at 3.10.0):
 * {@code java org.opensearch.search.aggregations.pipeline.PipelineBucketStats > java-bucket-stats-3.3.0.txt}.
 */
public final class PipelineBucketStats {
    public static void main(String[] args) throws Exception {
        double[][] rows = {{1, 5, 10, 1}, {2, 3, 0, 0}, {3, 4, 4, 1}, {4, 1, -2, 1}};
        double[][] none = new double[0][];
        for (String path : new String[] {"t>a", "t>_count"}) {
            for (BucketHelpers.GapPolicy gap : BucketHelpers.GapPolicy.values()) {
                String tag = (path.endsWith("a") ? "a" : "count") + "." + gap.getName();
                PipelineRecordings.run("percentiles." + tag,
                    new PercentilesBucketPipelineAggregationBuilder("p", path).gapPolicy(gap), PipelineRecordings.terms(rows));
                PipelineRecordings.run("extended." + tag,
                    new ExtendedStatsBucketPipelineAggregationBuilder("p", path).gapPolicy(gap), PipelineRecordings.terms(rows));
            }
        }
        double[] percents = {0.0, 33.3, 50.0, 99.9, 100.0};
        PipelineRecordings.run("percentiles.unkeyed",
            new PercentilesBucketPipelineAggregationBuilder("p", "t>_count").setPercents(percents).setKeyed(false),
            PipelineRecordings.terms(rows));
        PipelineRecordings.run("percentiles.keyed",
            new PercentilesBucketPipelineAggregationBuilder("p", "t>_count").setPercents(percents),
            PipelineRecordings.terms(rows));
        PipelineRecordings.run("percentiles.none",
            new PercentilesBucketPipelineAggregationBuilder("p", "t>_count").setPercents(new double[0]),
            PipelineRecordings.terms(rows));
        PipelineRecordings.run("percentiles.empty",
            new PercentilesBucketPipelineAggregationBuilder("p", "t>_count"), PipelineRecordings.terms(none));
        PipelineRecordings.run("percentiles.empty_unkeyed",
            new PercentilesBucketPipelineAggregationBuilder("p", "t>_count").setKeyed(false), PipelineRecordings.terms(none));
        PipelineRecordings.run("extended.sigma0",
            new ExtendedStatsBucketPipelineAggregationBuilder("p", "t>_count").sigma(0.0), PipelineRecordings.terms(rows));
        PipelineRecordings.run("extended.sigma3_5",
            new ExtendedStatsBucketPipelineAggregationBuilder("p", "t>_count").sigma(3.5), PipelineRecordings.terms(rows));
        PipelineRecordings.run("extended.empty",
            new ExtendedStatsBucketPipelineAggregationBuilder("p", "t>_count"), PipelineRecordings.terms(none));
        double[][] one = {{1, 5, 10, 1}};
        PipelineRecordings.run("extended.one",
            new ExtendedStatsBucketPipelineAggregationBuilder("p", "t>_count"), PipelineRecordings.terms(one));
        refused("fail.percents", () -> new PercentilesBucketPipelineAggregationBuilder("p", "t>a").setPercents(new double[] {101.0}));
        refused("fail.percents_negative", () -> new PercentilesBucketPipelineAggregationBuilder("p", "t>a").setPercents(new double[] {-1.0}));
        refused("fail.sigma", () -> new ExtendedStatsBucketPipelineAggregationBuilder("p", "t>a").sigma(-1.0));
    }

    static void refused(String name, Runnable make) {
        try {
            make.run();
            System.out.println(name + " accepted");
        } catch (Exception e) {
            System.out.println(name + " " + e.getClass().getName() + " " + e.getMessage());
        }
    }
}
