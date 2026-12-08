# Refuse new binary encoders without changing existing float segments

Stock 3.10.0 accepts a Faiss HNSW `encoder: {"name":"binary"}` and
quantizes the vectors. This node previously accepted the same mapping but
wrote its existing unquantized Lucene HNSW codec. Its scores can differ even
on the audit's small fixture. Binary quantization is not implemented by this
change. [ADR 0086](../../adr/0086-knn-engines-and-models-are-native.md) defines
the existing Faiss-labelled Lucene format; that format remains readable.

## Acceptance criteria

- AC-1: new binary-encoder mappings, including mapping updates and an index
  inheriting an index/component template, receive an explicit unsupported
  refusal. Method-less float HNSW remains accepted. New Faiss `flat`
  contracts now refuse under [truthful admission](../knn-faiss-hnsw-admission/SPEC.md);
  historical flat fields remain loadable.
- AC-2: new dynamic templates naming the binary encoder are refused before
  any document can silently acquire an unquantized field from them.
- AC-3: stored mappings with the formerly accepted encoder still load and
  round-trip, with and without pinned analyzers. An unrelated mapping update
  remains possible. The new-request parser cannot opt into legacy acceptance.
- AC-4: a previously written unquantized segment with the historical mapping
  returns the same IDs, scores and source through HTTP after reopening; new
  writes retain its existing unquantized semantics. No codec is swapped.

Template definitions retain their existing deferred mapping-validation
contract; index creation validates the resolved mapping. A legacy index must
be reindexed into a newly created supported mapping to change encoders.
For new HNSW fields, select explicit Lucene without a Faiss encoder. This
selects full-float HNSW and does not provide stock binary behavior. No native Faiss interchange or binary parity is claimed.
