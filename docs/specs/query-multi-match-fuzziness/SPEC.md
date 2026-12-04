# `fuzziness` on a `multi_match` query

## Serves

`multi_match` with `fuzziness` was refused ("[multi_match] [fuzziness] is not supported by this node yet"), and so was `prefix_length` with or without it. `match` with `fuzziness` is served ([query-match-fuzziness](../query-match-fuzziness/SPEC.md)). Invariant: I-13 (REST matches OpenSearch 3.10.0).

## Change

- **`best_fields` and `most_fields`** with `fuzziness` build each field's query as `match` builds it with the same options (`MultiMatchQuery` extends `MatchQuery`, and `MultiMatchQueryBuilder.doToQuery` hands it `fuzziness`, `prefix_length`, `max_expansions` and `fuzzy_transpositions`): each analysed term of a text field a fuzzy query, a keyword field's whole text one. The fields combine as they do without it, by `dis_max` with the type's tie breaker, each field's boost applied, a field whose type cannot take a fuzzy query matching nothing under `lenient`.
- **`prefix_length`** is read, and a negative one refused with `illegal_argument_exception` "No negative prefix length allowed.", as `MultiMatchQueryBuilder.prefixLength` refuses it after the parse's own checks. Without `fuzziness` it changes nothing.
- **`fuzzy_transpositions`** is kept for the fuzzy queries.

- **Still differs:**
  - `bool_prefix` with `fuzziness` stays refused: its fuzzy terms are not built here.
  - `fuzzy_rewrite` stays refused, as on `match`.

## Acceptance criteria

- AC-1: a `best_fields` or `most_fields` `multi_match` with `fuzziness` builds, for each field, the query a `match` with the same text and fuzzy options builds, combined by `dis_max` with the type's tie breaker and the field's boost.
- AC-2: `prefix_length`, `max_expansions` and `fuzzy_transpositions` reach each fuzzy query; a negative `prefix_length` is refused with Java's message.
- AC-3: through HTTP, a misspelt term matches with `fuzziness` over several fields and not without it.

## Test plan

- `crates/reader/src/dsl/queries/full_text_fuzzy_tests.rs`: parsing and the built query.
- `crates/node/tests/it/search_match_fuzziness.rs`: through HTTP.

## S3 request budget

None: query building only.

## Switch

None: it serves what was refused, as Java does.
