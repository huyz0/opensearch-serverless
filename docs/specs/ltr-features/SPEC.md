# Spec: standalone LTR features (`/_ltr/_feature`)

Stock learning to rank also stores single features apart from feature sets: `PUT|POST|GET|DELETE /_ltr[/{store}]/_feature/{name}` and a paged `GET /_ltr[/{store}]/_feature` (compat report, Learning to Rank). They answered 400 no handler. The storage decision is [ADR 0130](../../adr/0130-ltr-features-are-a-third-document-set.md).

## Acceptance criteria

- AC-1: `PUT|POST /_ltr[/{store}]/_feature/{name}` with `{"feature":{"name"?,"params"?,"template_language"?,"template"}}` stores the feature (`201 created`, `200 updated`), checked as a feature of a set is (non-empty name not `_`-prefixed, `template` an object or string, `params` strings, `template_language` mustache); a `name` that differs from the path, or no `feature` object, is a 400.
- AC-2: `GET|DELETE /_ltr[/{store}]/_feature/{name}` read and remove it (`_id` `feature-<name>`, `found`, `_source` `{name, type: "feature", feature}`; 404 when absent), and `GET /_ltr[/{store}]/_feature` pages the features in name order with `prefix`, `from` and `size` as feature sets and models do.
- AC-3: a store that was never created answers 404 on every feature route, and a feature is only in its own store; deleting a store removes its features. A store made before this kind existed has no marker for it: its features read as none and the first put makes the set.
- AC-4: a feature costs what a feature set costs (a marker read, then one blob; a put adds a blob PUT and a marker swap) and nothing lists.

## Cost

Per request as a feature set: the marker register and one content blob. Idle stores make no request. At most 1,000 features per store, the bound of every document set.

## Not covered

`_featureset/{name}/_addfeatures/{query}` (copying stored features into a set) and the feature count in `_ltr/_stats`.
