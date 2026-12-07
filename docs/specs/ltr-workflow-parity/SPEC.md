# Stock LTR workflow parity

The reference is OpenSearch 3.10.0 with LTR 3.10.0.0. The contract covers the [stock XGBoost migration](../ltr-stock-xgboost/SPEC.md), including feature-set queries, normalized models, and three-primary-shard searches.

## Acceptance criteria

- AC-1: A named `sltr` feature-set query matches every candidate document. Its score is the sum of active feature scores, with zero for a missing feature. `matched_queries` reports the name and, when requested, that score. A filter contributes zero to the main score. `ltr_log` keeps the raw scores and distinguishes missing from zero.
- AC-2: A model export returns the uploaded definition as a string, array, or object, and always includes `feature_normalizers`. A model written before definition shapes were recorded retains its stored text. The evaluator keeps accepting both legacy saved models and stock dumps.
- AC-3: A model accepts stock `standard` normalization (`mean`, `standard_deviation`) and `min_max` normalization (`minimum`, `maximum`). Normalizers are keyed by existing feature names and apply before scoring. Invalid names, kinds, bounds, and parameters are refused. Feature logs still show the raw input.
- AC-4: New ordinary multi-shard indexes honor stock's implicit routing-shard count. Explicit settings still take precedence. Existing descriptors with no routing-shard count keep their original routing. With equal shard membership and document order, equal scores merge by primary shard order and then by the shard's hit order, as the stock recording demonstrates.
- AC-5: Model upload, export, and cold resolution keep their S3 request budgets, and repeated uses of a feature set in one shard search share its resolution. Normalization works in the already reserved scoring vector. No request or worker polls for LTR metadata.

[ADR 0071](../../adr/0071-learning-to-rank-is-ported-natively.md) describes LTR evaluation and storage. [ADR 0132](../../adr/0132-new-ordinary-indexes-record-stock-routing-shards.md) describes the routing default. Compare both engines through the same stored-model upload, read, rescore, named query, and feature log requests. Distributed order is defined for indexes with the same routing and within-shard document order. Independently rebuilt or merged indexes can have different Lucene document IDs.

Upload models with nonempty normalizers after upgrading every reader that can serve their searches. An earlier reader can still read the stored definition text and scores it with its original evaluator, without applying the new transforms.

Feature templates use the shard's existing query support. Parent/child joins inside a feature template return a query error.
