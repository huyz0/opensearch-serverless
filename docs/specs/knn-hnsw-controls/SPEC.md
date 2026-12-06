# Apply bounded HNSW query controls

Apply parsed query controls only to explicit Lucene full-float HNSW. Historical
Faiss labels retain their existing codec/default search but explicitly refuse
query controls or configured mapping ef_search: this backend is a Lucene graph,
so native Faiss tuning semantics are not implemented. No stored format is
converted. Quantized, on_disk and IVF controls remain separate.

## Acceptance criteria

- AC-1: public REST queries over explicit Lucene full-float HNSW
  mappings show a deterministic difference between shallow/deep effort against
  independent scalar exact L2 truth. Per-query ef_search expands the candidate depth with a final-k floor. Enabled rescore uses the pinned stock first
  pass formula, explicit false retains existing effort, and boolean true stays
  distinct from an object with default factor one. Candidates never replace
  final k, including filtered and nested HNSW.
- AC-2: in the main query tree (the validation prerequisite scope), query depth above 10000 is explicitly refused; unserved radial depth
  and model/radial rescore, byte/non-float/encoded controls, implicit/default or legacy-Faiss tuning and explicit-control explain combinations get precise refusals before query-triggered warming or partial vector
  execution. Storage modes previously refused remain refused. Absence of both stored and query
  controls preserves existing defaults, stored files and mapping engine defaults.
- AC-3: reserve bounded candidate/frontier/visited/target scratch before engine
  execution, including zero-segment construction and every actually prepared
  hybrid narrowing filter. An adversarial 30000-document, 32-dimension search at
  depth10000 fits an enforced allocator ceiling. Warm HTTP operation counts
  and bytes remain zero; low-memory searches refuse before vector execution.

Only existing full-float HNSW storage is served: candidate scores are already
full-precision, and the engine's final-k reduction retains those scores. No
quantized reranking or generalized Faiss parity is claimed. Model nprobes,
radial models and grouped IVF remain separate qualification tracks.

The selected oversampling arithmetic follows k-NN 3.10.0.0
[RescoreContext](https://github.com/opensearch-project/k-NN/blob/3.10.0.0/src/main/java/org/opensearch/knn/index/query/rescore/RescoreContext.java).
[ADR 0004](../../adr/0004-bounded-memory-and-streaming.md) and
[ADR 0131](../../adr/0131-new-faiss-hnsw-mappings-are-refused.md) apply. Existing stored labels follow ADR0086; fresh Faiss contracts follow ADR0131.

Separate post_filter, rescore-query and aggregation-filter trees retain their
existing validation timing; this slice does not claim pre-warm validation there.
The Lucene stock fixture remains unchanged and is replayed in full for its recorded steps, naming the radial-rescore refusal. New Faiss HNSW creates are already refused by the admission prerequisite; dependent recorded Faiss searches are NOT-RUN. Separate existing-index HTTP fixtures reconstruct historical labels over native Lucene files to verify unchanged untuned behavior and precise tuning refusals. They are not stock Faiss file or recall evidence.

The historical no-query Rust effort default remains k, which differs from stock Lucene's indexEF/default100. Explicit index.knn.algo_param.ef_search is refused at create501 and settings-update400; templates may store it, but matching creates revalidate and refuse it. No running-index indexEF application is claimed.

Qualification follows the persisted method: explicitly named Lucene HNSW, float
or omitted data_type, no encoder and no declared mode/compression. Preserve the
historical reader engine enum default separately. Genuinely omitted engines in stored descriptors remain omitted on public echoes, without manufacturing a Lucene opt-in or dropping Faiss parameters. Fresh engine-omitted HNSW methods select the unsupported Faiss default and are refused by the admission prerequisite. The global serializer remains unchanged by this slice. Older records may already contain an
explicit Lucene label after that prior serialization; the original request
cannot be recovered. Stored labels/data are preserved and controls follow that
stored plain-Lucene contract, without a native-Faiss provenance claim. Reindex
from original source with an explicit method when the original Faiss/encoder
semantics are required. A legacy mapping carrying unsupported stored ef_search
receives an explicit refusal even without a query override; reindex without that
configuration rather than silently ignoring it.

The enforced allocator cases distinguish maximum candidate queues/exhaustive
fallback from actual graph traversal. The valid tiny/high-M codec fixture is
written with the native public codec API because current flush heuristics omit
tiny graphs; it qualifies the supported reader shape, not a fresh32-document
flush graph or Java interoperability. Fixed per-segment scratch includes the
native512-connection bulk/neighbor buffers. Cold metadata opens retain existing
cost; isolated tests disable at-open warming, prime metadata and assert no
additional query-triggered vector/store work on refusal.

During a mixed-version rollout, normal REST shard execution uses the receiving
Rust coordinator's local Reader implementation. Route tuned requests to upgraded
nodes or upgrade all serving frontends: older frontend binaries retain their
previous accepted-but-ignored behavior. No capability negotiation or wire-version
bump is added; WireVersion::SHELL remains3.10.0. The existing Java forwarded-query
codec gains no k-NN support from this change. Already-qualified plain Lucene
float HNSW fields need no stored-format upgrade or reindex for these controls.
