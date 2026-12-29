# The `script_score` query, and the k-NN plugin's `knn_score` script

## Serves

The stock `script_score` query (`ScriptScoreQueryBuilder`) and the k-NN plugin's `knn` script language, recorded at 3.10.0 in fixtures/compat/knn-options/knn-faiss-search.json (step "script_score knn_score"). [knn-plugin-api](../knn-plugin-api/SPEC.md) AC-32 left that step refused because the node refused every `script_score` query.

## Change

- `{"script_score":{"query":Q,"script":S,"boost":B,"min_score":M}}` is served. `query` and `script` are required; `query` defaults to nothing (a missing one is 400 `[script_score] requires a [query]`). Unknown keys are 400.
- A script of `lang: expression`, or `lang: painless` while the `native_compile` switch is on, scores each document Q matches with the script's value alone (the query's own score reaches the script as `_score`), as `function_score` with that one function and `boost_mode: replace` does; `min_score` drops documents scoring below it; `boost` multiplies the result. It shares the script rules of [function-score-script](../function-score-script/SPEC.md) and [painless-script-score](../painless-script-score/SPEC.md) (params, source bound, stored ids).
- `lang: knn`, `source: knn_score`, `params: {field, query_value, space_type}` is the plugin's exact search: every document Q matches that holds a vector in `field` scores by the field's space, the way a `knn` query scores it (`l2`: `1 / (1 + squared distance)`). Over an exact-only field (no ANN graph) the spaces `l2`, `l1`, `linf`, `cosinesimil` and `innerproduct` are served; over an ANN field only `space_type: l2` over a field mapped `l2` is served, and another space is refused. A field that is not a `knn_vector`, or a `query_value` of the wrong length is 400 with a stated reason. It runs as a radial `knn` search with threshold 0 and Q as its filter, so it is exact over Q's documents and makes the requests a `knn` search does; a `min_score` then floors the boosted score (`docs/specs/stock-vector-queries/SPEC.md` AC-5).
- Not served: a `script_score` inside `post_filter` or an aggregation filter (as `knn`), and the plugin's `hamming` and `l1`/`linf` spaces.

## Acceptance criteria

- AC-1: with an expression script, `script_score` returns the documents Q matches scored by the script alone, equal hit for hit to the same script in `function_score` with `boost_mode: replace`; `boost` and `min_score` apply.
- AC-2: `query` and `script` are required and unknown keys are refused, with the stock messages.
- AC-3: `lang: knn` / `knn_score` over an `l2` field scores every document Q matches with a vector as the recorded stock node did (the "script_score knn_score" step replays), and the answer is the same set and order as an exact brute-force scan.
- AC-4: `lang: knn` with a space the field cannot serve, a field mapped in another space, a wrong-length `query_value`, or a missing param is refused 400 with a stated reason. A `min_score` beside it keeps the documents whose boosted score reaches it (`docs/specs/stock-vector-queries/SPEC.md` AC-5).

## Tests

See VERIFIED.md.

## S3 request budget

Unchanged: a `knn_score` search reads the same vector files as a `knn` search over the same documents; an expression script reads doc values as `function_score` does.

## Switch

None: no downside (the query was refused before), so no setting. Painless scripts keep their `native_compile` switch.

## Risks

A document without a vector is not scored by `knn_score` here; stock's answer for that is not recorded. A script scoring negative is handled as `function_score` handles it, which may differ from stock's `script_score` message; that message is not recorded.
