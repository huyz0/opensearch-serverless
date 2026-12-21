# Select fields and settings on named indices

Follow OpenSearch 3.10 `TransportGetFieldMappingsIndexAction` and
`TransportGetSettingsAction`. Selection runs against the descriptor already
read for a named index. Global discovery would resolve every catalog match
and stays out of scope. Keep the existing optional bare setting names.

## Acceptance criteria

- AC-1: Field mapping reads match comma-separated exact names and star patterns on full paths, including object children and multi-fields. Skip object containers, omit misses and emit each match once under its leaf name.
- AC-2: Settings reads apply star patterns anywhere in full or bare keys, including defaults. Keep flat and nested responses and omit unmatched indices.
- AC-3: Reject malformed boolean options before storage access on named metadata reads. Bare flags mean true. See [field defaults](../field-mapping-defaults/SPEC.md) for supported types.
- AC-4: Selecting multiple fields or settings from one concrete index costs one descriptor GET and no other storage operations. Charge expanded field results to the request breaker.
