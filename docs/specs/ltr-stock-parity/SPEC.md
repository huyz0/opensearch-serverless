# Stock LTR parity: raw XGBoost saved models and the legacy root

Audit of the native LTR port against the stock plugin's source (opensearch-learning-to-rank-base at 89d1f17, LTR 3.10.0.0). The port already serves the store routes, standalone features, stock stats, `sltr` rescore, `ltr_log`, linear, RankLib (MART, LambdaMART, Random Forests) and `model/xgboost+json` ([ADR 0071](../../adr/0071-learning-to-rank-is-ported-natively.md), [stock XGBoost](../ltr-stock-xgboost/SPEC.md)). This spec closes two gaps found by that audit and lists the rest.

## Acceptance criteria

- AC-1: `model/xgboost+json+raw` accepts the JSON `save_model` writes. Split features come from `feature_names`, each of which must be in the feature set; every `feature_types` entry must be `float` and match `feature_names` in length. A node is a split when both children are not -1, its threshold is `split_conditions`, a leaf scores its `base_weights` entry, a missing value follows `default_left`, and `base_score` is ignored, as the stock parser does. The objective is `learner.objective.name`, with the stock set (`binary:logitraw`, `rank:ndcg`, `rank:map`, `rank:pairwise`, `reg:linear` as margin; `binary:logistic`, `reg:logistic` as sigmoid); any other objective is a 400. A top-level `missing_as_zero` is honoured.
- AC-2: the store routes answer under `/_opendistro/_ltr` as they do under `/_ltr` and `/_plugins/_ltr`.

## Cost

No store request changes. The raw form builds the dump's bounded node arrays and takes the same decode reservation as `model/xgboost+json`.

## Still different from stock (not built here)

- `template_language` `derived_expression` and `script_feature` (feature sets accept `mustache` only).
- The `validation` block on feature, feature set and model puts (stock runs the query once before saving).
- RankLib rankers other than MART, LambdaMART and Random Forests (stock loads whatever RankLib's factory loads).
- `sltr` with a `model` outside a rescore `rescore_query` (refused 400; stock scores every hit).
- The stock cache settings `ltr.caches.max_mem`, `ltr.caches.expire_after_write`, `ltr.caches.expire_after_read` (replaced by `serverless.ltr.*`).
- The store as a real `.ltrstore` index.
