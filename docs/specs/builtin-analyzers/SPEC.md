# Spec: built-in analyzers on a text field

Mappings from stock clients and templates name `keyword`, `whitespace`, `simple`, `stop` or `english` as a text field's `analyzer`; any analyzer but `standard` was refused as unsupported (compat report M-23).

## Acceptance criteria

- AC-1: a `text` field accepts `analyzer` `keyword`, `whitespace`, `simple`, `stop` or `english` (Lucene's `EnglishAnalyzer`: possessives, lowercase, English stop set, Porter stems), and its values are indexed with Lucene's analyzer of that name (`stop` with Lucene's English stop set, as `StopAnalyzerProvider` defaults).
- AC-2: `match`, `match_phrase`, `multi_match`, `match_phrase_prefix` and `match_bool_prefix` terms, a `term` query and a `query_string` term on such a field are analysed by the same analyzer, so an indexed term and a searched term agree.
- AC-3: a `search_analyzer` or `search_quote_analyzer` that differs from the analyzer, in either direction, is refused as unsupported at mapping time.
- AC-4: a prefix, wildcard, regexp or fuzzy query on such a field is refused with a typed 400 (they need the analyzer's `normalize`), as it is on a pinned field; so is each other part that already refuses a pinned field (highlight, suggest, intervals, more_like_this).
- AC-5: `standard` fields are unchanged; no setting is needed and no request is added.

## Cost

None: the analyzers run in the node, the mapping carries the name, and an index without them pays nothing.

## Not covered

The other language analyzers, custom analyzers from `index.analysis`, and `normalize` for multi-term queries. The differential check against Java output for each analyzer is not run here: the terms come from lucene-rust's ports of `WhitespaceAnalyzer`, `SimpleAnalyzer`, `StopAnalyzer` and `KeywordAnalyzer`. The error text for a refused prefix query on one of these fields says "pins the analyzer", which is the pinned field's wording.
