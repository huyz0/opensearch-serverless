# `multi_match` of types `phrase_prefix` and `bool_prefix`

## Serves

The `[multi_match] type [phrase_prefix]` and `[bool_prefix]` refusals of [compatibility](../../compatibility.md). Search-as-you-type boxes and client libraries send them over several fields; a probe of common client bodies found both answered 400 here.

## Change

Ported from `MultiMatchQuery.buildFieldQueries` and `MultiMatchQueryBuilder.fromXContent`'s checks (server/src/main/java/org/opensearch/index/search/MultiMatchQuery.java, index/query/MultiMatchQueryBuilder.java) at OpenSearch 3.10.0.

- `phrase_prefix` builds each resolved field's query as `match_phrase_prefix` builds it (the `slop`, `max_expansions` (default 50) and `zero_terms_query`), and `bool_prefix` as `match_bool_prefix` builds it (the `operator` and `minimum_should_match`). Field boosts and `lenient` apply as for the other types.
- The fields combine as a disjunction max with the tie breaker: `0` by default for `phrase_prefix` and `1` for `bool_prefix` (`Type.tieBreaker()`).
- Refused as stock does: `slop` other than 0 with `bool_prefix` ("[slop] not allowed for type [bool_prefix]") and `fuzziness` with `phrase`, `phrase_prefix` or `cross_fields` ("Fuzziness not allowed for type [...]"). `fuzziness` with the other types stays refused as not served.
- `bool_prefix` (and `match_bool_prefix`) of a text ending in whitespace, as a search-as-you-type box sends between words, has no prefix: its terms combine as `match` combines them, since the last term ends before the text does. This was refused before.
- `zero_terms_query: all` makes a `bool_prefix` of a text with no terms match every document, as stock's `zeroTermsQuery()`.
- `max_expansions` below 1 is refused as stock does ("Max expansions must be strictly great than zero."); for the types other than `phrase_prefix` it is read and changes nothing, as in stock without a `fuzziness`.
- What the single-field queries refuse (a text with synonyms, a `bool_prefix` text ending in a character that is not a letter, digit or whitespace) is refused here too, whatever `lenient` says: `lenient` reads only a field's refusal as matching nothing.

## Acceptance criteria

- AC-1: a `phrase_prefix` over fields is the disjunction max of each field's `match_phrase_prefix`, boosted, with tie breaker 0; `bool_prefix` the same of each `match_bool_prefix`, with tie breaker 1.
- AC-2: the stock refusals above answer their stock messages, and a text this node does not serve is refused under `lenient` too.
- AC-4: a `bool_prefix` of a text ending in whitespace is its terms, and of a text with no terms is every document under `zero_terms_query: all`.
- AC-3: over a node, each type answers the same hits as the single-field query on one field.

## S3 request budget

None added: the queries run over the segments the search already reads, as their single-field forms do.

## Switch

None: a refusal becomes an answer.

## Tests

`crates/reader/src/dsl/queries/full_text_tests.rs`; `crates/node/tests/it/multi_match_prefix.rs`.
