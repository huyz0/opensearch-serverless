# Preview built-in analyzers through the existing reader route

OpenSearch 3.10 registers these analyzers in `PreBuiltAnalyzers`.
Use the same Lucene implementations as indexing for simple, whitespace
and stop, and Lucene's default ClassicAnalyzer for explicit previews.
Keep indexed analyzer resolution ahead of native fallback as in
`TransportAnalyzeAction.getAnalyzer`. This change adds no mapping types.

## Acceptance criteria

- AC-1: Global GET and POST expose simple, whitespace, stop and classic with token types, UTF-16 offsets, case and position gaps. Explanations identify the requested analyzer.
- AC-2: Indexed requests preserve the 100-position gap and missing-index errors. Mapped fields using simple, whitespace and stop agree with named analysis. Existing custom analyzers and pins retain precedence.
- AC-3: Global and warm requests add zero storage operations. Preserve the existing token limit. Reserve setup and input scratch before construction and verify the boundary and observed peak.
