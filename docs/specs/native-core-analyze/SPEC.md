# Expose the mapped core analyzers through analyze

GET/POST `/_analyze` and `/{index}/_analyze` accept `simple`, `whitespace`
and `stop`. Reuse the same built-in factory already used by indexing and
lexical search. This is opt-in by analyzer name and changes no defaults,
mapping, query, publication or visibility behavior.

## Acceptance criteria

- AC-1: GET/POST global/index analysis of all three names matches recorded
  stock OpenSearch 3.10.0 REST tokens, including case, punctuation, digits,
  UTF-16 offsets, stop gaps and multi-value/trailing-stop final state.
- AC-2: reserve native setup and three times the largest input byte length
  before constructing each analyzer. Production-factory tests cover the exact
  limit and one byte below. Low-budget HTTP returns 429, releases charges and
  remains usable. Measured cold/warm HTTP allocation stays within reservations,
  including nonempty escaped keyword/whitespace arrays with bounded streaming
  clients and 4 MiB refusal/recovery checks.
- AC-3: global calls add zero BlobStore operations/bytes. Index calls retain
  existing open cost; assert exact cold empty-index cost and warm zero cost.
- AC-4: preserve the 10,000-token boundary, missing-index errors, unknown
  analyzer refusals, standard/keyword/English and valid extension-pin dispatch.
- AC-5: replay stock REST indexing, refresh and lexical searches for the mapped
  core analyzers through a booted node; compare complete normalized responses
  on refresh-visible data. Record the shipped lexical inventory and remaining
  gaps separately.

## Budgets and risks

No store write, LIST, timer or new read path. Global calls cost zero requests;
index calls use the existing shard open, then zero additional requests warm.
The existing 64 KiB English setup allowance conservatively covers these simpler
chains. Retain the owned-input capacity allowance and per-token response charge.
No new setting is needed: callers explicitly select the analyzer.

Stock is the released 3.10.0 distribution; the pinned Lucene Rust revision is
`33d52ed0d59cd27ff70d93b0672bb0bedf3bb5e2`. Source availability alone is not
runtime evidence. Record public REST responses and observe the existing refusal
before changing the handler.

Existing decisions: [built-in analyzers](../../adr/0129-built-in-analyzers-ride-the-field-analyzer-name.md), [bounded memory](../../adr/0004-bounded-memory-and-streaming.md) and [extension pins](../../adr/0053-the-analyzer-extension-point.md).

Prerequisite: [escaped response admission](../analyze-output-budget/SPEC.md), isolated on `fix/analyze-output-budget`. This slice uses its escaped-size/capacity charging unchanged.
