# The `phrase` suggester

## Serves

A search box's "did you mean" over a whole phrase sends a `phrase` suggestion; the `term` suggester ([search-term-suggest](../search-term-suggest/SPEC.md)) corrects one word at a time. Until now a `phrase` suggestion was answered 400 here.

## Change

Ported from `PhraseSuggestionBuilder.fromXContent`, `PhraseSuggester.innerExecute`, `NoisyChannelSpellChecker`, `CandidateScorer`, `DirectCandidateGenerator`, `MultiCandidateGeneratorWrapper`, `WordScorer` with `StupidBackoffScorer` and `LaplaceScorer`, `Correction`, and `PhraseSuggestion`'s entry and option merge (server/src/main/java/org/opensearch/search/suggest/phrase/, Suggest.java) at OpenSearch 3.10.0.

- A `phrase` object holds `field` (required), `analyzer`, `size` (5), `shard_size` (`size`, at least 5), `gram_size` (1: stock detects a shingle filter in the field's analyzer, and no analyzer here has one), `real_word_error_likelihood` (0.95, above 0), `confidence` (1.0, not below 0), `max_errors` (0.5, above 0), `separator` (a space), `force_unigrams` (true), `token_limit` (10, at least 1), `direct_generator` (an array of generators), `smoothing` (`stupid_backoff` with `discount` 0.4, or `laplace` with `alpha` 0.5; the default scorer is stupid backoff at the float 0.4f as stock builds it) and `highlight` (`pre_tag`, `post_tag`).
- A generator holds `field` (required) and the term suggester's `size`, `sort`, `suggest_mode`, `accuracy`, `string_distance`, `max_edits`, `max_inspections`, `max_term_freq`, `prefix_length`, `min_word_length` and `min_doc_freq`, with the same defaults. No generator means one on the phrase's field.
- A shard analyses the text, draws each token's candidates with `DirectSpellChecker` and finds the best corrections by the noisy channel: the words' scores come from the field's term statistics (a bigram or trigram joined by the separator is looked up as a term, as stock does), the input phrase's own score times `confidence` is the cut-off, and at most `max_errors` words differ (a count from 1, else that fraction of the words, rounded).
- The answer is one entry for the whole text (`offset` 0, `length` in UTF-16 units) with options `{"text","highlighted"?,"score"}`. The shards' entries merge by option text with the best score and the greatest cut-off, ordered by score then text, cut to `size`; one shard's answer keeps its order.
- `suggest` may mix `term` and `phrase` suggestions; they are written by name, `phrase#<name>` under `typed_keys`.
- Refused as stock does, with stock's messages: a missing `field`, an unmapped field, a bad value of each option above, an unknown key.
- Refused as not served yet: `collate`, `linear_interpolation` smoothing, a generator's `pre_filter` and `post_filter`, an `analyzer` other than `standard` or `keyword`, `shard_size` times `max_inspections` over 10,000 for a generator, more than 100 tokens over a request's suggestions, and a request that scores more than 1,000,000 candidate words on a shard, summed over its suggestions (stock has no such bound).
- The refusals of `suggest` stand: a scroll, a document-level security identity, a `_rank_eval` request.

## Acceptance criteria

- AC-1: the body parses with stock's defaults, and each bad option fails with stock's message; `collate` and the other unserved options fail naming themselves.
- AC-2: over a shard, a misspelt phrase gets corrections of its words best first, kept above the confidence cut-off, with at most `max_errors` words changed; stupid backoff and Laplace score as stock's formulas; a phrase that is already the best gets no option at `confidence` 1.
- AC-3: the highlight tags wrap the changed words; an unmapped field and `collate` are refused.
- AC-4: the shards' entries merge by option text with the best score; ordered and cut to `size`; shards that analysed the text apart fail as the term suggester's do.
- AC-5: the search reserves the entry, the candidate sets and the option list before it runs; the path budget refuses a request that would pass it.
- AC-6: over a node, a `phrase` suggestion beside a `term` one is written by name, with `typed_keys` `phrase#name`, and a warm one makes no object-store request.

## S3 request budget

None added on a warm shard: statistics are read through the segments the shard holds open, as the term suggester does. Cold, the terms blocks read are fetched as any term query fetches them.

## CPU

At most the term suggester's walks per token (one generator walk each), plus word scores for each candidate path: the paths are bounded by 1,000,000 scores a request, each score at most three term lookups, memoised per term.

## Memory

Reserved before the search runs: for each token a candidate set of `shard_size` candidates, the lookup memo (bounded by 100,000 entries), the correction queue of `shard_size` entries.

## Switch

None: a refusal becomes an answer.

## Tests

`crates/reader/src/dsl/suggest_phrase_tests.rs`, `crates/reader/src/suggest_phrase_tests.rs`, `crates/reader/src/suggest_all_tests.rs`, `crates/node/tests/it/phrase_suggest.rs`.
