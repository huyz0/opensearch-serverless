# Stock XGBoost models in serverless LTR

Accept the XGBoost tree dump used by OpenSearch LTR 3.10.0.0 under `model/xgboost+json`. Reuse the existing evaluator and storage paths. The stock parser is [XGBoostJsonParser.java](https://github.com/opensearch-project/opensearch-learning-to-rank-base/blob/89d1f174e366e3273461d3d53c6539579fb28380/src/main/java/com/o19s/es/ltr/ranker/parser/XGBoostJsonParser.java).

The [LTR workflow parity spec](../ltr-workflow-parity/SPEC.md) extends this release's model export and normalizer behavior.

## Acceptance criteria

- AC-1: Accept a nonempty array of named trees and the stock `splits` envelope through model creation. Evaluate numerical splits using the feature set's ordinals, a strict less-than threshold, and a zero base margin. Recognize stock margin and sigmoid objectives.
- AC-2: Through `sltr` rescore and its feature logs, distinguish a missing feature from a true zero. Respect the dump envelope's boolean `missing_as_zero`. Preserve legacy scoring for existing saved-model payloads, linear, and RankLib.
- AC-3: Refuse malformed shapes, unknown features or objectives, invalid child pointers, non-finite values, and excessive depth or tree count. Use the existing model byte, feature, depth and tree limits.
- AC-4: Import and read a stock-shaped model through the normal store route. Model creation from a feature set uses the existing S3 operations with no LIST. Model parsing and scorer dispatch add no store operations and no per-hit allocations.
- AC-5: A cold XGBoost load reserves decoder scratch separately from the retained model. It refuses a load when the pool can hold the read buffer and model but lacks decoder space. After a successful load, only the retained cache charge remains.
- AC-6: Charge model upload JSON before expanding nested values, and return 429 before a store read if the request pool cannot hold the expansion. Refuse a stock dump with feature normalizers. Accept the empty normalizer map in a stock export.
- AC-7: Cold loads reserve the stored JSON separately from retained feature and model allocations. The decoder charges recorded tokens and their text separately, so padding and long strings in saved models fit when their actual decoding and retained state fit. The stock sigmoid retains positive subnormal scores when the stock evaluator does.

## Cost and rollout

The format is selected by the model payload. Existing definitions are read in their current format. Dumps build the same bounded tree representation on upload or cache load, with no segment or model storage format changes. No polling and no extra requests.

The open-indexes pool covers temporary decode memory for both XGBoost forms. A node under memory pressure can return 429 on a cold load that has room for the retained model and lacks room for decoding.

For a model near the evaluator's tree-depth bound, send the definition as JSON text. A structured definition also counts the REST envelope against the document parser's nesting limit.

The [stock recording](../../../fixtures/stock-plugins/ltr-xgboost.json) covers the source workflow on OpenSearch 3.10.0 with LTR 3.10.0.0. It includes standalone feature creation, ranking scores, both logging modes and an invalid-model refusal. As in the stock recording, the model's `missing_as_zero` affects scoring. The log specification separately controls whether a missing value is written as zero.

[ADR 0071](../../adr/0071-learning-to-rank-is-ported-natively.md) defines native evaluation and the store layout. Upload stock dumps with their original `model/xgboost+json` type and embedded feature names, using the array or `splits` definition. A GET returns the stored definition as a JSON string, which can be sent back as the definition on upload. Use a new model ID, compare scores and feature logs through shadow searches, then switch the ID in the rescore request. To roll back, restore the prior ID.
