# 0211: Custom analyzers are built from the stock analysis settings

**Status:** Accepted after two independent reviews (2026-12-12), each briefed with the options and not the conclusion; they agreed on every decision below, so no tie-break ran.

## Context

Stock clients create indices with `index.analysis.{analyzer,tokenizer,filter,char_filter,normalizer}.<name>.*`. Today the node serves `standard`, five built-ins and WASM `ext_` pins, and refuses every other analysis key. The index descriptor holds its settings as opaque flat JSON shared with the Java shell, which builds analyzers from the same keys through its `AnalysisRegistry`.

## Decision

- **Storage:** the flat `index.analysis.*` keys are stored verbatim in the descriptor settings. No new descriptor field, no compiled form: the Java shell reads the same keys. Settings already arrive with the descriptor on every writer and reader open, so there is no new blob request.
- **Engine:** a table-driven resolver in `oss-doc` (`lucene::custom`) maps OpenSearch component names and parameters to the lucene-rust analysis factory (`CustomAnalyzer`), and is the one place the writer, the reader and `_analyze` build an analyzer. The built-ins stay as the fallback by name. `ext_` keys stay with the extension tier; every other analysis key belongs to the resolver.
- **Mutability:** final after create, as pins are; an update of any `index.analysis.*` key is refused. Closed-index updates are a later slice.
- **Unsupported parts:** a component, parameter or resource path (`synonyms_path`, `stopwords_path`) the resolver does not know is refused at create with a typed 400 naming it, after building the analyzer once as a dry run. A writer or reader open that cannot build an index's analyzers fails loudly; it never falls back to `standard`.
- **Multi-term queries** (prefix, wildcard, regexp, fuzzy) on a field with a custom analyzer are refused as they are for built-ins, until the normalizer slice.
- **No switch:** an index that defines no analysis pays nothing, and the cost of one that does is bounded by caps (definitions per index, bytes per definition, inline list bytes) and by size limits on grams and shingles (the Java's diff limits and an absolute bound). An analyzer is rebuilt on each shard open; a cache by descriptor is a later optimisation.

## Refused

- A compiled form in a new descriptor field: a second writer to keep in step with the Java shell.
- Routing custom analyzers through the WASM tier: a different trust and cost tier, and stock names are expected.
- A new crate: an extra dependency edge for a table; revisit past about 1,000 lines.

## Slices

1. Resolver, create-time validation, writer and reader use, `match`-family query time.
2. `multi_match`, `query_string`, `search_analyzer`, `search_quote_analyzer`.
3. `_analyze` with inline `tokenizer`, `filter`, `char_filter` and `field`.
4. Wider component coverage: word delimiter, stemmers (English), snowball, elision, keep and keyword marker are in; synonyms are in for a plain chain, as the rules are read through the chain before them.
5. `normalizer` on keyword fields (done for `term`-like reads: every other read is refused), then multi-term normalisation.
6. Updates on a closed index.

## Consequences

- The table must be checked against Java output for each component it admits.
- A mixed fleet is safe because create refuses what the Rust side cannot build and the Java shell builds the same keys itself.
