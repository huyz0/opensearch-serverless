/*
 * Records what stock OpenSearch 3.10.0's IndexNameExpressionResolver
 * resolves index expressions to, over one fixed cluster state, for every
 * pairing of a set of expressions and a set of IndicesOptions, with and
 * without data streams. Each row is
 * `options<TAB>wildcards<TAB>data_streams<TAB>expressions<TAB>result`:
 * options and wildcards are comma-joined enum names (options in a fixed order), expressions are
 * `|`-joined (`(none)` is none), and the result is the sorted names
 * comma-joined, or `!` and the exception's simple class name and message.
 *
 * Rows whose options start with `empty:` are over a state with no index.
 * The state: open logs-1 and closed logs-2 under alias logs; metrics under
 * hidden alias secret; hidden .hidden-1; frozen cold; data stream events
 * backed by hidden .ds-events-1.
 *
 * Compile and run against the 3.10.0 jars:
 *   CP="$(ls jars/*.jar | tr '\n' ':')"
 *   javac -proc:none -nowarn -cp "$CP" -d out ResolveRecordings.java
 *   java -cp "$CP:out" org.opensearch.cluster.metadata.ResolveRecordings > resolve.txt
 */
package org.opensearch.cluster.metadata;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.EnumSet;
import java.util.List;
import java.util.Map;
import java.util.stream.Collectors;

import org.opensearch.Version;
import org.opensearch.action.support.IndicesOptions;
import org.opensearch.action.support.IndicesOptions.Option;
import org.opensearch.action.support.IndicesOptions.WildcardStates;
import org.opensearch.cluster.ClusterName;
import org.opensearch.cluster.ClusterState;
import org.opensearch.common.settings.Settings;
import org.opensearch.common.util.concurrent.ThreadContext;
import org.opensearch.core.index.Index;

public final class ResolveRecordings {
    static IndexMetadata index(String name, boolean closed, boolean hidden, boolean frozen, String alias, boolean aliasHidden) {
        Settings.Builder s = Settings.builder()
            .put(IndexMetadata.SETTING_VERSION_CREATED, Version.CURRENT)
            .put(IndexMetadata.SETTING_NUMBER_OF_SHARDS, 1)
            .put(IndexMetadata.SETTING_NUMBER_OF_REPLICAS, 0)
            .put(IndexMetadata.SETTING_INDEX_UUID, name + "-uuid");
        if (hidden) s.put("index.hidden", true);
        if (frozen) s.put("index.frozen", true);
        IndexMetadata.Builder b = IndexMetadata.builder(name).settings(s);
        if (closed) b.state(IndexMetadata.State.CLOSE);
        if (alias != null) b.putAlias(AliasMetadata.builder(alias).isHidden(aliasHidden ? Boolean.TRUE : null).build());
        return b.build();
    }

    public static void main(String[] args) throws Exception {
        IndexMetadata ds = index(".ds-events-1", false, true, false, null, false);
        Metadata.Builder m = Metadata.builder()
            .put(index("logs-1", false, false, false, "logs", false), false)
            .put(index("logs-2", true, false, false, "logs", false), false)
            .put(index("metrics", false, false, false, "secret", true), false)
            .put(index(".hidden-1", false, true, false, null, false), false)
            .put(index("cold", false, false, true, null, false), false)
            .put(ds, false)
            .put(new DataStream("events", new DataStream.TimestampField("@timestamp"), List.of(ds.getIndex()), 1));
        ClusterState state = ClusterState.builder(new ClusterName("rig")).metadata(m).build();
        IndexNameExpressionResolver resolver = new IndexNameExpressionResolver(new ThreadContext(Settings.EMPTY));

        String[][] expressions = {
            {},
            { "_all" },
            { "*" },
            { "logs-*" },
            { "*", "-metrics" },
            { "l*", "-logs-*" },
            { "-metrics", "logs-1" },
            { ".hid*" },
            { "*hid*" },
            { "logs" },
            { "secret" },
            { "sec*" },
            { "events" },
            { "ev*" },
            { "nope" },
            { "nope", "metrics" },
            { "x*" },
            { "logs-2" },
            { "logs-2", "metrics" },
            { "_bad" },
            { "cold" },
            { "logs", "metrics" },
            { "metrics", "*", "-logs-1" },
            { "" },
            { ".*" },
            { "*", "-.ds-*" },
            { "nope", "logs-2" },
            { "x*", "logs-*" },
            { "logs-2", "logs" },
            { "*", "-_all" },
            { "<foo" },
            { "*", "-logs" } };
        List<IndicesOptions> options = new ArrayList<>();
        options.add(IndicesOptions.strictExpandOpen());
        options.add(IndicesOptions.lenientExpandOpen());
        options.add(IndicesOptions.strictExpand());
        options.add(IndicesOptions.strictExpandHidden());
        options.add(IndicesOptions.strictExpandOpenAndForbidClosed());
        options.add(IndicesOptions.strictExpandOpenAndForbidClosedIgnoreThrottled());
        options.add(IndicesOptions.strictSingleIndexNoExpandForbidClosed());
        options.add(IndicesOptions.lenientExpandHidden());
        options.add(IndicesOptions.lenientExpandOpenHidden());
        options.add(new IndicesOptions(EnumSet.noneOf(Option.class), EnumSet.of(WildcardStates.CLOSED, WildcardStates.HIDDEN)));
        options.add(
            new IndicesOptions(
                EnumSet.of(Option.FORBID_ALIASES_TO_MULTIPLE_INDICES, Option.FORBID_CLOSED_INDICES),
                EnumSet.of(WildcardStates.OPEN)
            )
        );
        options.add(new IndicesOptions(EnumSet.of(Option.IGNORE_ALIASES), EnumSet.of(WildcardStates.OPEN)));
        options.add(new IndicesOptions(EnumSet.of(Option.ALLOW_NO_INDICES), EnumSet.of(WildcardStates.CLOSED)));
        options.add(new IndicesOptions(EnumSet.of(Option.FORBID_CLOSED_INDICES), EnumSet.of(WildcardStates.CLOSED)));
        options.add(new IndicesOptions(EnumSet.of(Option.ALLOW_NO_INDICES), EnumSet.noneOf(WildcardStates.class)));
        options.add(
            new IndicesOptions(
                EnumSet.of(Option.IGNORE_ALIASES, Option.IGNORE_UNAVAILABLE, Option.ALLOW_NO_INDICES),
                EnumSet.noneOf(WildcardStates.class)
            )
        );
        options.add(new IndicesOptions(EnumSet.of(Option.IGNORE_ALIASES, Option.IGNORE_UNAVAILABLE), EnumSet.noneOf(WildcardStates.class)));
        for (IndicesOptions o : options) {
            for (boolean dataStreams : new boolean[] { true, false }) {
                for (String[] e : expressions) {
                    String result;
                    try {
                        String[] names = resolver.concreteIndexNames(state, o, dataStreams, e);
                        result = Arrays.stream(names).sorted().collect(Collectors.joining(","));
                    } catch (Exception x) {
                        result = "!" + x.getClass().getSimpleName() + ":" + x.getMessage();
                    }
                    System.out.println(
                        flags(o) + "\t" + names(o.getExpandWildcards()) + "\t" + dataStreams + "\t" + (e.length == 0 ? "(none)" : String.join("|", e)) + "\t" + result
                    );
                }
            }
        }
        empty(resolver, options, new String[][] { {}, { "_all" }, { "*" }, { "logs" }, { "x*" } });
    }

    /** The same rows over a state with no index at all, marked `empty` before the options. */
    static void empty(IndexNameExpressionResolver resolver, List<IndicesOptions> options, String[][] expressions) {
        ClusterState state = ClusterState.builder(new ClusterName("rig")).build();
        for (IndicesOptions o : options) {
            for (String[] e : expressions) {
                String result;
                try {
                    String[] names = resolver.concreteIndexNames(state, o, true, e);
                    result = Arrays.stream(names).sorted().collect(Collectors.joining(","));
                } catch (Exception x) {
                    result = "!" + x.getClass().getSimpleName() + ":" + x.getMessage();
                }
                System.out.println(
                    "empty:" + flags(o) + "\t" + names(o.getExpandWildcards()) + "\ttrue\t"
                        + (e.length == 0 ? "(none)" : String.join("|", e)) + "\t" + result
                );
            }
        }
    }

    static String flags(IndicesOptions o) {
        List<String> f = new ArrayList<>();
        if (o.ignoreUnavailable()) f.add("IGNORE_UNAVAILABLE");
        if (o.ignoreAliases()) f.add("IGNORE_ALIASES");
        if (o.allowNoIndices()) f.add("ALLOW_NO_INDICES");
        if (o.allowAliasesToMultipleIndices() == false) f.add("FORBID_ALIASES_TO_MULTIPLE_INDICES");
        if (o.forbidClosedIndices()) f.add("FORBID_CLOSED_INDICES");
        if (o.ignoreThrottled()) f.add("IGNORE_THROTTLED");
        return String.join(",", f);
    }

    static String names(EnumSet<?> set) {
        return set.stream().map(Enum::name).sorted().collect(Collectors.joining(","));
    }
}
