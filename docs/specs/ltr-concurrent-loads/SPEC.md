# Concurrent LTR cache loads

Cold requests for the same LTR model or feature set share one load on a node. The cache identity is the existing resolver's deployment, store, object kind and name. Fresh entries use the existing TTL. Refresh and load stay on demand. See [ADR 0071](../../adr/0071-learning-to-rank-is-ported-natively.md).

## Acceptance criteria

- AC-1: Parallel cold lookups of one model share 3 GETs, 0 PUTs and 0 LISTs on the emulator. Parallel unchanged TTL refreshes share 1 GET. Fresh lookups make no store requests.
- AC-2: Concurrent lookups share the result of an active load, including a failure. A later lookup can retry. Distinct keys may load independently, up to 128 active loads per resolver. The node memory budget bounds their scratch.
- AC-3: A store-scoped clear invalidates its active loads. Existing callers can finish, new callers get a retryable refusal while the invalidated load drains, and the load cannot populate the cache after the clear. A retained model or feature set keeps its memory reservation until the final reference drops, including across eviction, replacement or clear.

The cache continues to resolve names per lookup. A feature set embedded in a model travels with its evaluator. This change does not pin model generations across separate shard requests.
