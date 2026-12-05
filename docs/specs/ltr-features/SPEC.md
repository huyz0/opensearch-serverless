# Spec: standalone LTR features (`/_ltr/_feature`)

Stock learning to rank also stores single features apart from feature sets: `PUT|POST|GET|DELETE /_ltr[/{store}]/_feature/{name}` and a paged `GET /_ltr[/{store}]/_feature` (compat report, Learning to Rank). They answered 400 no handler. The storage decision is [ADR 0130](../../adr/0130-ltr-features-are-a-third-document-set.md).

## Acceptance criteria

- AC-1: `PUT|POST /_ltr[/{store}]/_feature/{name}` with `{"feature":{"name"?,"params"?,"template_language"?,"template"}}` stores the feature (`201 created`, `200 updated`), checked as a feature of a set is (non-empty name not `_`-prefixed, `template` an object or string, `params` strings, `template_language` mustache); a `name` that differs from the path, or no `feature` object, is a 400.
- AC-2: `GET|DELETE /_ltr[/{store}]/_feature/{name}` read and remove it (`_id` `feature-<name>`, `found`, `_source` `{name, type: "feature", feature}`; 404 when absent), and `GET /_ltr[/{store}]/_feature` pages the features in name order with `prefix`, `from` and `size` as feature sets and models do.
- AC-3: a store that was never created answers 404 on every feature route, and a feature is only in its own store; deleting a store removes its features. A store made before this kind existed has no marker for it: its features read as none and the first put makes the set.
- AC-4: a feature costs what a feature set costs (a marker read, then one blob; a put adds a blob PUT and a marker swap) and nothing lists.

- AC-5: `POST /_ltr[/{store}]/_featureset/{name}/_addfeatures/{query}` copies the stored features whose names match `query` into the set (made when absent): a trailing `*` is a prefix, otherwise the whole name. A name already in the set is a 400, replaced in place with `merge=true`; a `query` matching no stored feature, or a store never made, is a 404; a `merge` that is not `true` or `false` is a 400. The match rule, the 404 and `merge` are read from the plugin's documentation from memory and not re-recorded against stock.
- AC-6: `GET /_ltr/_stats` reports each store's `feature_count` beside `model_count` and `featureset_count`, counted from the feature set's names as the others are (one more marker read; a store made before the kind existed counts 0).

## Cost

Per request as a feature set: the marker register and one content blob. Idle stores make no request. At most 1,000 features per store, the bound of every document set.

`_addfeatures/{query}` reads the stored features' marker once and one blob for each match (at most the store's 1,000), then the set's marker and blob, and writes the set as a put does.

## Not covered

`routing` and `version` on `_addfeatures`.
