# `lenient` on a `match` query

## Serves

`match` with `lenient` was refused ("[match] [lenient] is not supported by this node yet"). `multi_match`, `simple_query_string` and `query_string` already read it. Invariant: I-13 (REST matches OpenSearch 3.10.0).

## Change

- **`lenient: true`**: where the field is mapped and is not a `text` field, and building its term or fuzzy query fails (a number field given `"abc"`, a fuzzy query on a field that cannot take one, a `geo_point`), the query matches nothing, as `MatchQuery.newLenientFieldQuery` builds a `MatchNoDocsQuery` when `termQuery` or `fuzzyQuery` throws under `lenient`.
- **Unchanged**: a query that builds is the query it was without `lenient`. A failure on a `text` field (a malformed `minimum_should_match`) stands, as Java's lenient catch wraps only the field's term and fuzzy queries. A refusal of this node ("is not supported by this node yet") stands, so leniency never hides a gap.
- **`lenient: false`**, the default, changes nothing.
- **Parse refusals**: a negative `prefix_length` and a `max_expansions` under 1 are refused while parsing, with `illegal_argument_exception` "[match] requires prefix length to be non-negative." and "[match] requires maxExpansions to be positive.", as `MatchQueryBuilder.prefixLength` and `maxExpansions` refuse them, so `lenient` never hides them.
- **Differs**: a metadata field (`_source`) and an unindexed field keep this node's refusal under `lenient`, where OpenSearch matches nothing.
- **Still refused**: `auto_generate_synonyms_phrase_query` and `fuzzy_rewrite` on `match`.

No blob request or round trip is added: the parse reads one boolean and the build tries the same query it built before. A lenient `match` without `fuzziness` takes the boxed form a fuzzy one takes, one allocation a clause.

## Acceptance criteria

- AC-1: a `match` with `lenient: true` on an integer field given text that is not a number, with or without `fuzziness`, and on a `geo_point` field, builds a query matching nothing; without `lenient` the same queries fail as before.
- AC-2: a `match` with `lenient: true` on a `text` or `keyword` field builds the query it builds without it, and a malformed `minimum_should_match` on a `text` field still fails.
- AC-3: over HTTP, a `match` with `lenient: true` on an integer field given text answers 200 with no hits, and without `lenient` answers 400.
- AC-4: a `match` with `lenient: true` and a negative `prefix_length` or a `max_expansions` of 0 is refused with OpenSearch's message, and a refusal of this node (an unindexed field) stands.
