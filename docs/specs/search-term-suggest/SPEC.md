# The `term` suggester

## Serves

The search body's `suggest` refusal of [compatibility](../../compatibility.md): a search box's "did you mean" sends a `term` suggestion beside its query, or alone. A probe of request bodies that Dashboards and common clients send found it answered 400 here.

## Change

Ported from `SuggestBuilder`, `SuggestionBuilder` and `TermSuggestionBuilder.fromXContent` with the setters' checks, `TermSuggester.innerExecute`, `DirectSpellcheckerSettings.createDirectSpellChecker`, `QueryPhase.execute` for a source of only suggestions, and `Suggest.reduce` with `TermSuggestion`'s option merge and orders (server/src/main/java/org/opensearch/search/suggest/, search/query/QueryPhase.java) at OpenSearch 3.10.0.

- A `suggest` object holds a global `text` and named suggestions, each a `text` and a `term` object with `field` (required), `analyzer`, `size` (5), `shard_size` (`size`, at least 5), `sort` (`score` or `frequency`), `suggest_mode` (`missing`, `popular` or `always`), `accuracy` (0.5), `string_distance` (`internal`, `damerau_levenshtein`, `levenshtein`, `ngram` or `jaro_winkler`), `max_edits` (2), `max_inspections` (5), `max_term_freq` (0.01), `prefix_length` (1), `min_word_length` (4) and `min_doc_freq` (0).
- Each shard analyses the text as the field is searched: the standard analyzer for a `text` field, the whole text for any other type, or the `analyzer` named (`standard` or `keyword`). Each token's options come from lucene's `DirectSpellChecker` over the shard's terms, at most `shard_size` of them.
- The response writes, in the order of their names as stock's `new Suggest(List)` sorts them, `"suggest":{"<name>":[{"text","offset","length","options":[{"text","score","freq"}]}]}` after the aggregations, `term#<name>` under `typed_keys`. The shards' options of one term merge by text, keeping the best score and summing the frequencies; they are ordered by score, then frequency, then text by its UTF-8 bytes (`frequency` puts frequency first) and cut to `size`. One shard's options keep its order, as stock keeps a lone answer.
- A source with a `suggest` key (even an empty one) and no query and no aggregations collects no hits and reports a total of 0, as stock does; nothing that orders, narrows or rescores hits runs for it. Known difference: an empty `aggs` object beside it still counts as no aggregations here.
- A body with `suggest` is never pruned to the shards its query can match: each shard's terms count.
- Refused with stock's message: `suggest` in a `_rank_eval` rated request. Refused as here only: a `shard_size` below 1 at parse (stock accepts it and fails in Lucene), `suggest` beside a scroll (each page would carry one shard's suggestions), and `suggest` for an identity with document-level security (403: the walk reads terms of documents the filter hides, as stock's security plugin refuses it).
- Refused as stock does, with stock's messages: an unmapped field, a missing or empty `field` or a missing text, a null where stock wants a value, an unknown key, an unknown suggester (`named_object_not_found_exception`), two suggestions of one name, and each option's bad value.
- Refused as not served yet: the `completion` suggester (the `phrase` one is [served](../search-phrase-suggest/SPEC.md)), a suggestion's `prefix` and `regex` (only a completion reads them), another `analyzer`, a `text` field whose analyzer an extension pins, `shard_size` times `max_inspections` over 10,000 (stock's default is 25), `prefix_length` 0 (a walk of every term of the field), and more than 100 terms over all of a request's suggestions (stock has no such bound).

## Acceptance criteria

- AC-1: the body parses with stock's defaults, and each bad option fails with stock's message.
- AC-2: over a shard, a token gets the terms within its edits, best first, at most `shard_size`; the modes, `max_term_freq` and `min_word_length` hold as stock's; a keyword field suggests for the whole text; over a node, a suggestion alone answers no hits with a total of 0, and one beside a query is written after the hits and the aggregations.
- AC-3: an unmapped field and what is not served are refused.
- AC-4: the shards' options merge by text with the best score and the frequencies summed, ordered by the sort and cut to `size`; shards that analysed the text apart fail with stock's message; over a node, an index of two shards answers the summed frequencies, and two indices that analyse the text apart answer 500 `search_phase_execution_exception`.
- AC-5: the search reserves each term's entry, `shard_size` options and one walk's candidates before it runs; a request walks at most 100 terms, summed over its suggestions, and more are refused; a warm suggestion makes no object-store request.
- AC-6: suggestions are written by name; a document-level security identity, a scroll and a `_rank_eval` rated request are refused `suggest`; shard pruning skips no shard of a body with `suggest`.

## S3 request budget

None added on a warm shard: the walk reads the field's terms through the segments the shard holds open. On a cold shard the terms blocks it reads are fetched as any term query fetches them; the requests scale with the bytes read, never with the documents. A source of only suggestions runs no query.

## CPU

Per token, at most two walks over the field's terms that share the token's first `prefix_length` characters (at least 1: `prefix_length` 0 is refused), each term checked by a banded edit distance; a token shorter than `min_word_length` (4) or in more than `max_term_freq` (1%) of the documents does no walk. Stock intersects Levenshtein automata with the terms dictionary and visits fewer terms; that is lucene-rust's port difference (docs/parity/suggest.md there) and its optimisation is follow-up work. A request walks at most 100 tokens, summed over its suggestions, so its CPU is at most 200 prefix walks. No per-token time was measured here.

## Memory

The search reserves, before it runs, an entry for each term the text can make (no more than its characters or 100) and `shard_size` options each, an option's term no longer than the token and two edits; and one walk's candidates, twice (its queue and its seen set), at most `shard_size` times `max_inspections` capped at 10,000, each a term no longer than the text and two edits.

## Switch

None: a refusal becomes an answer, and a request without `suggest` is unchanged.

## Tests

`crates/reader/src/dsl/suggest_tests.rs`, `crates/reader/src/suggest_term_tests.rs`, `crates/reader/src/suggest_reduce_tests.rs`, `crates/node/tests/it/term_suggest.rs`.
