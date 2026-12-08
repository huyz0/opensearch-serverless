# 0194: Stock faiss hnsw mappings are admitted, behind a persisted setting

Status: accepted (two independent reviews agreed, 2026-12-08)

## Context

[Truthful admission](../specs/knn-faiss-hnsw-admission/SPEC.md) (#1713) refused every new `knn_vector` whose method is `hnsw` on the `faiss` engine, named or defaulted, because the node writes a Lucene HNSW graph under that label. [ADR 0086](0086-knn-engines-and-models-are-native.md) had accepted serving the label with the Lucene codec after an independent review. Stock 3.x documents and templates name `faiss`, so every such create failed on the first call, while the same segment bytes were accepted for a method-less field.

## Decision

- A new setting, `serverless.knn.faiss_hnsw.enabled`, a dynamic persisted cluster setting, default `true`. On, a new faiss `hnsw` field is accepted and stored under the engine name the client wrote, as ADR 0086 stage 1 says. Off, the refusal of #1713 applies unchanged (create 400, mapping addition 501, nothing persisted).
- The difference stays disclosed: `ef_search` is not Faiss's, recall is Lucene's, and files do not interchange with a Faiss reader. Stored fields are never relabelled by the setting in either direction.
- The default is on because the loss is a documented approximation, and the alternative is that stock mappings do not load. No new request, no memory: the check is one atomic load at a create or mapping update.
- A per-index override is not built: the setting guards admission at create, and the index's own mapping records what it holds.

## Alternatives rejected

- Keep the refusal: breaks stock clients and templates for a label difference the node already documents.
- Admit with no setting: loses the way back for an operator who wants only native graphs.
