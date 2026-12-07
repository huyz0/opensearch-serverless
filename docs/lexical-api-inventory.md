# Lexical API exposure inventory

Inventory at serverless main `011fccdd`, OpenSearch 3.10.0 and pinned Lucene
Rust `33d52ed0d59cd27ff70d93b0672bb0bedf3bb5e2`. This is an exposure map,
not a claim that every upstream parameter is compatible. Detailed restrictions
and recorded suites remain in [compatibility](compatibility.md).

| Surface | Shipped serverless behavior | Available engine capability / gap |
| --- | --- | --- |
| Text indexing and mapped search analysis | `standard`, `keyword`, `whitespace`, `simple`, `stop`, `english`; shared `oss-doc::lucene::builtin` factory; explicit `ext_` pins | Lucene Rust also provides language, classic, pattern, fingerprint, ICU and other analysis modules; these are not exposed as arbitrary stock index analysis definitions |
| `_analyze` | Global/index GET/POST, text arrays, standard/keyword/English, pinned modules | This change exposes the already-mapped simple/whitespace/stop chains; field selection, custom tokenizer/filter chains, normalizers, explain and configurable token limit remain refused |
| Full-text queries | match/phrase/phrase-prefix/bool-prefix; all six multi_match types; query_string/simple_query_string; combined_fields; common; more_like_this text input | Explicit analyzer overrides mostly accept standard only; liked documents and some rewrite/quote parameters remain refused |
| Term/positional queries | term/terms/terms_set, prefix/wildcard/regexp/fuzzy, text ranges, intervals and span families | Some mapped-analyzer multi-term operations, fuzzy/range span_multi and interval scripts remain refused |
| Compound and relevance | bool/dis_max/constant_score/boosting/function_score; named queries, rescore, explain; hybrid fusion | Query-specific explanation and hybrid restrictions remain as documented; this lane changes no vector behavior |
| Auxiliary public APIs | count, validate, termvectors/mtermvectors, templates, msearch, rank_eval, highlighting, suggest and percolation | See per-endpoint restrictions, including termvector filters/per-field analyzers and supported highlighter/query combinations |

The engine's `docs/parity.md` and analysis/queryparser/highlighter area ledgers
show broader native capability than the REST adapters expose. Availability does
not establish stock analyzer defaults, memory admission or API parity.

Existing work checked before selection: all open serverless PRs, plus analyzer
PRs #1676 (mapped core analyzers), #1678 (mapped English) and #1692 (English
analyze), already merged. No open competing lexical implementation was found.
Vector controls, exact vector mappings, gRPC and operational k-NN routes are
owned separately. Root refresh #1765 is independent; this slice uses concrete
index refresh and does not modify its coordinator.
