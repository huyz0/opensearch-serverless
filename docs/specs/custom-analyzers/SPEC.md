# Spec: custom analyzers from `index.analysis`

Stock clients create indices with `index.analysis.analyzer`, `tokenizer`, `filter` and `char_filter` definitions and name the analyzers in their mappings. Until now every such key was refused at create ([ADR 0211](../../adr/0211-custom-analyzers-are-built-from-the-stock-analysis-settings.md)).

## Acceptance criteria

- AC-1: a create may define `custom` analyzers (a tokenizer, char filters and token filters, each a built-in of OpenSearch or a definition of the index with `type` and parameters) and name them as a `text` field's `analyzer`; the field's values are indexed with that analyzer.
- AC-2: `match`, `match_phrase`, `multi_match` and `query_string` terms on such a field are analysed by the same analyzer, so an indexed term and a searched term agree; the tail overlay of a not yet published commit indexes with it too.
- AC-3: the descriptor stores the flat `index.analysis.*` keys as given (arrays as JSON arrays), the form the Java shell's `AnalysisRegistry` reads.
- AC-4: a create that defines a component, type or parameter this node does not know, a path-based resource (`*_path`), a normalizer, an analyzer named `default*`, or past the caps (64 analyzers, 256 components, 64 KiB, gram sizes over 100 or past the Java's `max_ngram_diff` and shingle diff), is refused with a typed 400 naming the setting; so is a field naming an analyzer the index does not define, or a `search_analyzer` that differs from the field's analyzer. A node that cannot build a stored definition refuses the open and never falls back to `standard`.
- AC-5: `index.analysis.*` is final after create: an update is refused.
- AC-6: an index that defines no analysis pays nothing: no extra request, no allocation per query.
- AC-9: a text field's `search_analyzer` and `search_quote_analyzer` (an analyzer the index defines, a built-in or `standard`) read a query apart from the index analyzer; a pin's module still reads and searches alike.
- AC-10: token filters `word_delimiter`, `word_delimiter_graph`, `snowball`, `stemmer` (`english`, `porter`, `light_english`, `minimal_english`, `porter2`), `elision`, `keep`, `keyword_marker` and `remove_duplicates` build with OpenSearch's parameters, lists inline; an `elision`, `keep` or `keyword_marker` without its list, another stemmer language, or a `*_path`, `type_table` or `keywords_pattern` parameter is a 400 at create naming it.
- AC-11: `synonym` and `synonym_graph` filters with inline `synonyms`, `expand` and `format` (`solr`, `wordnet`) expand at index and query time. OpenSearch reads the rules through the analyzer's chain before the filter; this node reproduces that only after a tokenizer without parameters, no char filters and at most `lowercase`, and refuses any other chain, more than 5,000 rules, 64 terms in a rule or 250,000 expanded mappings (rules x terms squared), `lenient`, `updateable`, `synonyms_path` and `synonyms_set` at create, naming the setting.
- AC-12: a `keyword` field naming a normalizer the index defines in `index.analysis.normalizer` (a keyword tokenizer with `lowercase`, `uppercase`, `asciifolding` without `preserve_original`, `trim` or `elision` filters and `mapping` or `pattern_replace` char filters) indexes and stores the normalised value, and `term`, `terms`, `match`, `multi_match`, `query_string`, `simple_query_string` and `terms_set` normalise the queried value; the `_source` is as sent. Every other read of the field (prefix, wildcard, regexp, fuzzy, range, sort, aggregations, `exists`, `docvalue_fields`, `fields`, highlight, collapse) is a 400, as is a normalizer the index does not define, the built-in `lowercase` normalizer on a keyword, normalizers named in a dynamic template (checked at document time, not at create), any other filter in a normalizer, or a tokenizer in one.
- AC-13: `_analyze` with `field` (over an index) analyses with the field's analyzer: a text field's own analyzer, `keyword` for a keyword field, its normalizer when it names one, the standard analyzer for a field the mapping does not hold; any other field type is a 400. `normalizer` runs a normalizer the index defines. `field` without an index, an unknown normalizer, the built-in `lowercase` normalizer and `normalizer` beside `analyzer` or inline parts are a 400. `explain` and `attributes` stay refused.
- AC-7: `_analyze` with an index in the path and an `analyzer` the index defines returns that analyzer's tokens; an undefined name is a 400.
- AC-8: `_analyze` with `tokenizer`, `filter` and `char_filter` (names or objects) builds the chain through the same resolver; an unknown component or parameter, a missing tokenizer, or an `analyzer` beside inline parts is a 400.

## Components in this slice

Tokenizers `standard`, `classic`, `uax_url_email`, `keyword`, `letter`, `whitespace`, `ngram`, `edge_ngram`, `path_hierarchy`, `pattern`. Token filters `lowercase`, `uppercase`, `asciifolding`, `trim`, `reverse`, `porter_stem`, `kstem`, `apostrophe`, `classic`, `length`, `truncate`, `limit`, `ngram`, `edge_ngram`, `shingle`, `stop` (inline `stopwords`, `_english_`, `_none_`). Char filters `html_strip`, `mapping` (inline `mappings`), `pattern_replace`.

## Cost

No request is added: the settings arrive with the descriptor a writer and a reader already read. Every analyzer is built once on an open (and once at create to check it).

## Not covered

multi-term normalisation (prefix, wildcard, range and sorting on a normalised keyword), the built-in `lowercase` normalizer on a keyword, `_analyze` with `normalizer` and `field`, synonym chains with other filters, stemmer languages other than English (the `snowball` filter takes its language), prefix, wildcard, regexp and fuzzy queries on these fields (refused as for a built-in, and on a field whose search analyzer differs from its index analyzer: also highlighting, `more_like_this`, `intervals` and suggesters), term vectors, percolate and dynamic-template analyzers (an indexer that was not given the index's analyzers refuses the field, never indexes it with `standard`), highlight, `analyzer.default`, and updates on a closed index. Later slices of the ADR.
