package org.opensearch.index.query;

import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.unit.Fuzziness;
import org.opensearch.index.search.MatchQuery;

import java.util.HexFormat;

/**
 * Writes the bytes OpenSearch 3.10.0 puts on the wire for a forwarded {@code match} query, as a search source
 * carries it ({@code writeNamedWriteable}): the defaults, each option a Rust node runs set away from its default,
 * and the options it refuses, one {@code name hex} line each. Compiled as {@code CardRecordings.java} is:
 * {@code java org.opensearch.index.query.MatchRecordings > java-match-3.10.0.txt}.
 */
public final class MatchRecordings {
    static void line(String name, QueryBuilder q) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.writeNamedWriteable(q);
        System.out.println(name + " " + HexFormat.of().formatHex(java.util.Arrays.copyOf(out.bytes().toBytesRef().bytes, out.size())));
    }

    public static void main(String[] a) throws Exception {
        line("match.default", new MatchQueryBuilder("title", "quick fox"));
        line("match.options", new MatchQueryBuilder("title", "quick fox").operator(Operator.AND)
            .minimumShouldMatch("75%").zeroTermsQuery(MatchQuery.ZeroTermsQuery.ALL).analyzer("standard")
            .boost(2.5f).queryName("q1"));
        line("match.fuzzy", new MatchQueryBuilder("title", "quick").fuzziness(Fuzziness.AUTO).prefixLength(1)
            .maxExpansions(10).fuzzyTranspositions(false).lenient(true));
        line("match.long", new MatchQueryBuilder("price", 42L));
        line("match.fuzzy_rewrite", new MatchQueryBuilder("title", "q").fuzzyRewrite("constant_score"));
        line("match.cutoff", new MatchQueryBuilder("title", "q").cutoffFrequency(0.01f));
        line("match.no_synonym_phrase", new MatchQueryBuilder("title", "q").autoGenerateSynonymsPhraseQuery(false));
        line("match.zero_terms_null", new MatchQueryBuilder("title", "q").zeroTermsQuery(MatchQuery.ZeroTermsQuery.NULL));
        line("match.fuzzy_custom_auto", new MatchQueryBuilder("title", "q").fuzziness(Fuzziness.customAuto(2, 6)));
    }
}
