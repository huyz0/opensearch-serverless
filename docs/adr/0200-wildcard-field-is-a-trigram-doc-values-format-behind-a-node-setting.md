# 0200: The wildcard field is a trigram doc-values format behind a node setting

**Status:** Accepted. The design was reviewed independently while the node wiring was built (PR 1934); the review's one wrong finding (an unbounded `terms` list) was checked and refuted against the code.

## Context

Stock `wildcard` fields answer `wildcard`, `regexp` and `prefix` queries on arbitrary substrings without scanning every term. lucene-rust ships a trigram doc-values format (`Substring90`) for it. Its query path decompresses blocks and its writer buffers grams without reserving against the node memory budget yet, so the field is not safe to serve by default.

## Decision

- Mapping type `wildcard` maps to a per-field `Substring90` format, marked by the `accelerated.substring` field attribute. On writer open the formats are restored from the mapping so a takeover or merge never drops the trigram index.
- Reads lower wildcard, regexp, prefix, term(s) and match-style queries on the field to the substring query. Sorting, aggregations, range, scripts and `docvalue_fields` are refused as not served; `field_caps` reports searchable and not aggregatable.
- The type is gated by the persisted node setting `serverless.wildcard.enabled`, default `false`: create and put-mapping refuse it when off. It stays off until memory reservation on query decompression and on flush/merge lands.
- Cold cost measured on the emulator and RustFS: 5 requests and 5 round trips, equal to a keyword term search over the same lines; warm 0. Index size +1.05% against keyword.

## Alternatives rejected

Default on now (an unreserved block decompression can exceed the node budget). An environment knob (breaks the persisted-settings rule). Restoring from segment attributes only (a first segment would still lose the format).
