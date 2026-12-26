package org.opensearch.index.query;

import org.opensearch.common.io.stream.BytesStreamOutput;
import org.opensearch.common.unit.Fuzziness;
import org.opensearch.index.search.MatchQuery;

import java.time.ZoneId;
import java.util.HexFormat;
import java.util.Map;

/**
 * Writes the bytes OpenSearch 3.10.0 puts on the wire for the full-text and pattern queries of a forwarded search
 * other than {@code match} ({@code match_phrase}, {@code multi_match}, {@code query_string},
 * {@code simple_query_string}, {@code prefix}, {@code wildcard}), as a search source carries them
 * ({@code writeNamedWriteable}): each at its defaults and with its options set, one {@code name hex} line each.
 * Compiled as {@code CardRecordings.java} is:
 * {@code java org.opensearch.index.query.TextQueryRecordings > java-text-queries-3.10.0.txt}.
 */
public final class TextQueryRecordings {
    static void line(String name, QueryBuilder q) throws Exception {
        BytesStreamOutput out = new BytesStreamOutput();
        out.writeNamedWriteable(q);
        System.out.println(name + " " + HexFormat.of().formatHex(java.util.Arrays.copyOf(out.bytes().toBytesRef().bytes, out.size())));
    }

    public static void main(String[] a) throws Exception {
        line("match_phrase.default", new MatchPhraseQueryBuilder("title", "quick fox"));
        line("match_phrase.options", new MatchPhraseQueryBuilder("title", "quick fox").slop(2)
            .zeroTermsQuery(MatchQuery.ZeroTermsQuery.ALL).analyzer("standard").boost(2f).queryName("p"));
        line("multi_match.default", new MultiMatchQueryBuilder("quick fox", "title", "body"));
        line("multi_match.options", new MultiMatchQueryBuilder("quick fox").field("title", 2f).field("body")
            .type(MultiMatchQueryBuilder.Type.MOST_FIELDS).operator(Operator.AND).minimumShouldMatch("2")
            .tieBreaker(0.3f).lenient(true).fuzziness(Fuzziness.ONE).prefixLength(1).maxExpansions(10)
            .zeroTermsQuery(MatchQuery.ZeroTermsQuery.ALL).fuzzyTranspositions(false));
        line("multi_match.phrase", new MultiMatchQueryBuilder("quick fox", "title").type(MultiMatchQueryBuilder.Type.PHRASE).slop(1));
        line("query_string.default", new QueryStringQueryBuilder("title:quick AND fox"));
        line("query_string.options", new QueryStringQueryBuilder("quick fox").defaultField("title").field("body", 3f)
            .defaultOperator(Operator.AND).analyzeWildcard(true).allowLeadingWildcard(false).phraseSlop(1)
            .minimumShouldMatch("1").lenient(true).fuzziness(Fuzziness.TWO).timeZone("UTC").escape(true));
        line("simple_query_string.default", new SimpleQueryStringBuilder("quick + fox"));
        line("simple_query_string.options", new SimpleQueryStringBuilder("quick fox").field("title", 2f)
            .defaultOperator(Operator.AND).flags(SimpleQueryStringFlag.AND, SimpleQueryStringFlag.PHRASE)
            .lenient(true).analyzeWildcard(true).minimumShouldMatch("1").fuzzyPrefixLength(1));
        line("prefix.default", new PrefixQueryBuilder("category", "cat-0"));
        line("prefix.options", new PrefixQueryBuilder("category", "CAT-0").caseInsensitive(true).rewrite("constant_score").boost(3f));
        line("wildcard.default", new WildcardQueryBuilder("category", "cat-?1*"));
        line("wildcard.options", new WildcardQueryBuilder("category", "CAT-*").caseInsensitive(true).queryName("w"));
    }
}
