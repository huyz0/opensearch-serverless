# Spec: document-level monitor answers and trigger conditions

Compat gap: a document-level run answered `input_results.results[0]` keyed by document (the plugin keys it by query id), selected documents with a trigger reader that took quotes off values and let an untagged query match `tag=""` (the plugin takes a value as written and matches nothing there), supported no `!` or parentheses, a dry run of a monitor with no checkpoint reported nothing, and an index empty at a monitor's first run missed the first documents written after it. Behaviour recorded from the stock 3.10.0 plugin in `fixtures/stock-plugins/alerting-doc-triggers.json` (recorder `alerting_doc_triggers.py`).

## Decision

- `input_results.results[0]` maps each query id that matched something to the documents it matched, `id|index`, ordered by index then id.
- A trigger condition is an expression over `query[tag=T]`, `query[name=N]` and `query[id=I]`, each the documents matched by a query with that tag, name or id; `&&` keeps documents on both sides, `||` joins them, `!` takes the matched documents the operand lacks, parentheses group and `&&` binds tighter than `||`. Spaces around a token and inside the brackets do not matter; a value is the text written, quotes included; text after a complete expression is ignored. An expression that does not parse gives `triggeredDocs: []` and an `error` text (`No matching right parenthesis.` or `Error while processing the trigger expression '<source>'`), as the plugin does.
- A dry run reads a shard it has no checkpoint for from its first document and marks nothing; a run that is not dry marks a shard it has no checkpoint for at its newest document, or before the first when it has none, so the first documents of an empty index are reported by the next run.

One write more, once: a first run over an empty shard stores its mark in the swap the run already makes, and later runs over a still-empty shard write nothing. The checkpoint of an empty shard is one more key in the register's existing checkpoint, written in the swap a run already makes.

## Acceptance criteria

- AC-1: the answer of a run is keyed by query id.
- AC-2: the conditions recorded, every operator, parentheses, quoted and empty values, `!` over the matched documents only, spaces, trailing text, select the plugin's documents.
- AC-3: a condition that does not parse, and one with an unmatched parenthesis, answer the plugin's `error`.
- AC-4: a dry run of a never-run monitor reads from the first document.
- AC-5: the first run over an empty index marks it before its first document, and the next run reports what was written.

## Gaps

- The order of `triggeredDocs` for `||` follows the left operand then the right as the plugin's does, and within one query the run's order (by id), which the recording does not distinguish from the plugin's order.
- A `query[...]` field other than `tag`, `name` and `id` is an error here; the plugin's answer for one was not recorded.
- Conditions nest at most 64 levels of `!` and parentheses; deeper is answered with the plugin's generic error text. The plugin's own limit is unrecorded.
- A shard that first appears after a monitor already has checkpoints is marked at its newest document, so documents written before its first run are not reported (unchanged).
- Queries sharing an id, or without one, collapse in `results[0]` (unchanged from the plugin's id keying).
