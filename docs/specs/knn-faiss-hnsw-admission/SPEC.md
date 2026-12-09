# Truthful admission of new Faiss HNSW mappings

The current writer stores a native Lucene HNSW graph for explicit Faiss HNSW
mapping requests. That label does not establish a Faiss implementation. Refuse
new requests that select it, while preserving stored historical graphs and
labels. Query-control refusal alone does not repair new-format admission.

## Acceptance criteria

- AC-1: new fields with method.name=hnsw and engine=faiss, or an omitted engine
  selecting that default, return a precise unsupported error through real
  create and mapping-update HTTP. Mixed updates persist nothing. Explicit
  Lucene HNSW remains accepted. Methodless baseline acceptance is unchanged.
- AC-2: template/component mappings and dynamic templates cannot introduce a
  new Faiss HNSW contract. Applying an old shared template to a fresh index
  uses fresh validation. Existing index legacy dynamic templates remain
  loadable and instantiate their historical graph format; identical/public-GET
  mapping echoes retain template priority without a descriptor write.
  Reordered semantic echoes are accepted and may rewrite the descriptor at
  GET1/PUT1, but never rewrite native vector segment files. New non-Faiss
  templates may be appended after the unchanged legacy prefix; changing that
  prefix while retaining Faiss templates is a precise501 refusal. A nonempty
  replacement list containing no Faiss templates is allowed, but
  adding a Faiss template back is a new unsupported contract. Explicit
  dynamic_templates:[] retains the old list under the existing merge limitation;
  this is not claimed as template clearing and remains a separate stock gap.
  Object member reordering is equivalent and array order remains significant.
  Duplicate JSON keys retain the existing parse refusal before comparison.
- AC-3: existing explicit/omitted engine labels and native graph files retain
  reads, append, actual merge and reopen. Legacy public mapping round trips
  remain accepted; changing a field's immutable method remains refused.
  No existing index is silently relabelled or converted.
- AC-4: existing model-backed IVF training/use remains unchanged. This does
  not add native Faiss files or model interchange. New model-free IVF belongs
  to an independently qualified engine=extended surface.
- AC-5: unchanged stock recordings show the deliberate accepted-stock/refused-
  Rust create difference. Dependent search checks must not be reported passed
  after a refused create. Legacy-search regressions remain separately positive.
- AC-6: eligibility walks borrowed mapper trees without expanding full field
  prefixes. Any semantic-template comparison is charged before allocation.
  Acquire comparison permits only immediately before nontrivial comparison;
  ordinary no-template updates and identical templates need no extra permit.
  Re-read eligibility after a lost descriptor CAS. Prove memory bounds and all BlobStore operation/byte deltas for
  successful no-op and refused mapping changes. Required local/hosted gates,
  whole-diff mutations and actual automatic/independent review precede merge.

Migration: explicitly select engine=lucene for new HNSW fields and reindex to
change existing field contracts. Existing methodless true-index behavior is
retained; it is not a native Faiss implementation promise. Stock Faiss HNSW
requests remain unsupported by this architecture until qualified separately.

## Setting (ADR 0194)

`serverless.knn.faiss_hnsw.enabled`, default `true`, dynamic. ACs 1, 2 and 5 describe the setting **off**; with it on, new faiss HNSW fields and templates are admitted as before #1713.

- AC-7: with the setting on, a new faiss `hnsw` field (named or default engine), a mapping update and a dynamic template are admitted; off, each refuses as AC-1 and AC-2 say; stored mappings load in both modes.
