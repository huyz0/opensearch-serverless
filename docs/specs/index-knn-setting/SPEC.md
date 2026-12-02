# A create accepts `index.knn`

## Serves

OpenSearch compatibility ([compatibility](../../compatibility.md)): almost every k-NN request creates its index with `"settings":{"index.knn":true}`, and the node refused that key as unknown (501). The node setting `serverless.knn.enabled` stood in for it.

## Change

- `index.knn` joins the settings a create reads ([index-create-settings](../index-create-settings/SPEC.md)): checked as a boolean, stored in the descriptor, and given to the mapping parse as the index's flag, so `false` refuses a `knn_vector` with a method in the k-NN plugin's words. The key arrives flat, nested or short (`knn`), as every create setting does.
- It is final, as in the k-NN plugin: `PUT /{index}/_settings` refuses it with the static-setting refusal.
- A create that omits it keeps today's behaviour: where the node accepts the type (`serverless.knn.enabled`, on by default), the index takes it as `true`.
- Not here: `index.knn.algo_param.ef_search` (still refused: the reader does not read an index-level `ef_search`), and a mapping update reading the descriptor's flag.

## Acceptance criteria

- AC-1: a create with `index.knn` `true` (flat, nested, or short, a boolean or the string) and a `knn_vector` mapping with a method answers 200 and the descriptor's settings hold `"index.knn":"true"`.
- AC-2: a create with `index.knn` `false` and a `knn_vector` with a method answers 400 with "Cannot set modelId or method parameters when index.knn setting is false" and writes no descriptor; with no vector field it answers 200.
- AC-3: a value other than `true` or `false` is 400 naming `index.knn`, and nothing is written.
- AC-4: `PUT /{index}/_settings` with `index.knn` is refused 501 and changes nothing.

## Test plan

AC-1 to AC-3: `crates/node/tests/server/index_route/knn_setting.rs`, each failing before (the key was refused 501). AC-4: `a_settings_update_refuses_index_knn_and_changes_nothing` in the same file (before, the create itself refused the key, and an update answered 400 unknown).

## S3 request budget

Unchanged: the setting rides in the descriptor a create already writes.

## Switch

None: it accepts what stock accepts, and an index that omits it behaves as before.

## Risks

- Stock's default for an absent `index.knn` is `false`; here it stays `true` where the node accepts the type, so a create stock refuses (a method without the setting) is accepted. Recorded as a difference.
- With `false`, a `knn_vector` without a method is refused here (stock accepts it and searches it exactly), because this writer builds the graph for every vector field.
- A mapping update does not read the stored flag yet, so it may add a method field to an index created with `false`.
