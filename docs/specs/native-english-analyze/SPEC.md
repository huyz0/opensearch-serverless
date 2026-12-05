# Native English analysis through the existing analyze endpoint

Expose the pinned Lucene Rust EnglishAnalyzer through GET/POST _analyze,
globally and for an unpinned index. Concurrent main already exposes mapped
English indexing and lexical queries through the shared built-in analyzer
factory (builtin-analyzers). Reuse that factory for this missing endpoint;
verify the existing full-text surface rather than reimplementing it.

## Acceptance criteria

- AC-1: real HTTP GET/POST returns English possessive removal, lowercasing,
  stop-word gaps and Porter stemming with the pinned Java offsets/types and
  positions. Multi-value offsets and index/global position gaps remain correct.
- AC-2: valid ext_ analyzer pins retain their existing dispatch and typed
  unavailable refusals; native english never substitutes for ext_english.
  An index whose required module cannot load retains its existing refusal.
  The pin namespace remains unchanged; unprefixed pin names are invalid.
- AC-3: charge fixed native setup plus three times the largest input byte length before construction (owned reusable string-reader capacity), separately from the
  existing per-token output charge. At-limit and one-byte-below tests use the
  production factory; low-budget HTTP refuses429, releases reservations and
  remains usable for standard analysis. A measured cold/warm allocator ceiling
  fits the reservation.
- AC-4: global analysis makes zero BlobStore operations/bytes. Index analysis
  retains the existing open cost; measure exact cold operations/bytes and
  assert warm zero operations/bytes. No new timer, model or per-document read.
- AC-5: standard/keyword, unknown analyzer/index, input/token bounds and
  unrelated pinned modules retain their behavior. Existing mapped English
  indexing/match/query-string and other FTS/hybrid REST fixtures pass on this
  base. The endpoint adds no analyzer default or highlight/ranking behavior.

The pin is75f1e4d and its native EnglishAnalyzer implements StandardTokenizer,
EnglishPossessiveFilter, LowerCaseFilter, StopFilter and PorterStemFilter.
Source availability alone is not runtime qualification. Use an observed
baseline refusal and a Java token oracle before claiming this surface works.

ADRs0004 and0053 govern memory and the existing pinned-analyzer contract. The endpoint is
opt-in by analyzer name. No stored format, default analyzer or pin changes.
