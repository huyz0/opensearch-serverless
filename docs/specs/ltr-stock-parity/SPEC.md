# Stock LTR parity: raw XGBoost saved models and the legacy root

Audit of the native LTR port against the stock plugin's source (opensearch-learning-to-rank-base at 89d1f17, LTR 3.10.0.0). The port already serves the store routes, standalone features, stock stats, `sltr` rescore, `ltr_log`, linear, RankLib (MART, LambdaMART, Random Forests) and `model/xgboost+json` ([ADR 0071](../../adr/0071-learning-to-rank-is-ported-natively.md), [stock XGBoost](../ltr-stock-xgboost/SPEC.md)). This spec closes two gaps found by that audit and lists the rest.

## Acceptance criteria

- AC-1: `model/xgboost+json+raw` accepts the JSON `save_model` writes. Split features come from `feature_names`, each of which must be in the feature set; every `feature_types` entry must be `float` and match `feature_names` in length. A node is a split when both children are not -1, its threshold is `split_conditions`, a leaf scores its `base_weights` entry, a missing value follows `default_left`, and `base_score` is ignored, as the stock parser does. The objective is `learner.objective.name`, with the stock set (`binary:logitraw`, `rank:ndcg`, `rank:map`, `rank:pairwise`, `reg:linear` as margin; `binary:logistic`, `reg:logistic` as sigmoid); any other objective is a 400. A top-level `missing_as_zero` is honoured.
- AC-2: the store routes answer under `/_opendistro/_ltr` as they do under `/_ltr` and `/_plugins/_ltr`.

- AC-3: `template_language: derived_expression` is a Lucene expression over the set's other features and the query's numeric params. A variable must be a feature of the set or a declared param, not both (400 at put otherwise); a param wins over a feature at search; a feature that did not match reads 0; derived features are computed after the query features, in set order, for `sltr` rescore and `ltr_log`. A feature-set `sltr` query (the filter form) with a derived feature is refused 400.
- AC-4: `template_language: script_feature` is an inline Painless score script (`lang` painless, `source`) run on every document. The feature's declared params are copied from the query into the script params, renamed by `params.extra_script_params`. A stored script `id`, `term_stat`, `feature_vector` and `extra_logging` are refused 400 at put. It runs through the `script_score` path, so it needs the Painless switch.

- AC-5: a feature or feature-set put that carries `validation: {params, index}` renders and parses each feature with `validation.params`; a missing declared param, a template that does not render or a query that does not parse is a 400 `Cannot store element, validation failed: ...` and nothing is stored. Stock then searches `validation.index`; this node does not (the store service is blob-only and the search would cost per PUT), so a field or mapping error surfaces at query time, and `validation.index` is not checked. Model puts ignore `validation`, as they already compile the definition against the set. Decided by three reviews (two for the static check, one for a real search; the tie-break chose the static check).

- AC-6: an `sltr` query with a `model` outside a rescore (top level, `bool`, `function_score`) scores each hit it matches with the model, as the stock `RankerQuery` does. One search scores at most `serverless.ltr.max_window` documents; the first beyond it fails the search 400 naming the setting, so the cost of the query is bounded where stock's is not. Inside a feature template it is refused. Decided by two independent reviews.
- AC-7: a `model/ranklib` definition headed `## Coordinate Ascent`, `## AdaRank`, `## Linear Regression`, `## RankBoost`, `## RankNet`, `## LambdaRank` or `## ListNet` is parsed from RankLib's text layout and scored as RankLib's `eval` does (a feature the set lacks, a missing weight or an unknown header is refused). Expected scores come from a transcription of RankLib's Java `eval`, not a RankLib run, so they are provisional.

## Cost

No store request changes. The raw form builds the dump's bounded node arrays and takes the same decode reservation as `model/xgboost+json`.

## Still different from stock (not built here)

- `script_feature` reading `feature_vector`, `term_stat` or `extra_logging`, and stored script ids.
- The `validation` search against `validation.index`, and `validation` on model puts (AC-5 checks the templates only).
- RankLib rankers beyond MART, LambdaMART, Random Forests and the text rankers of AC-7 (none known).
- `sltr` with a `model` scores at most `serverless.ltr.max_window` documents a search (stock scores every hit).
- The stock cache settings `ltr.caches.max_mem`, `ltr.caches.expire_after_write`, `ltr.caches.expire_after_read` (replaced by `serverless.ltr.*`).
- `ltr.caches.*` are not accepted: they are node config in stock, with no alias mechanism here, and reading and ignoring them is forbidden; use `serverless.ltr.*`.
- The store as a real `.ltrstore` index: not searchable, absent from `_cat/indices`, not named by an index ACL. Decided against building it by two reviews: a hidden index adds a shard and write-log lifecycle and a second source of truth for a small metadata store ([ADR 0071](../../adr/0071-learning-to-rank-is-ported-natively.md)).
