# `script_score`, `script_fields`, `_script` sort and the `script` query in Painless

## Serves

[ADR 0069](../../adr/0069-painless-source-compiles-in-rust-with-java-classes-as-functions.md) and [painless-front-end](../painless-front-end/SPEC.md): the first hook that sends Painless source to the engine's Rust front end. R14.6's remaining script gap.

## Change

- `script_score` accepts `lang: painless`, or no `lang` (stock's default), when the node's `serverless.scripting.painless.native_compile` switch is on (`OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE`, default off). Off, the refusal is the one this node gave before, word for word.
- The source goes to the engine as written (`SOURCE_SCRIPT` blob). The engine compiles it, checks it runs exactly as Painless does, and refuses it with the reason when it does not: 400 `script_exception`, "compile error ..." for what Painless rejects, "does not serve" or "does not run ... as Painless does" otherwise.
- `doc['f']` fields read by a constant name are mapped from the index mapping: `long`/`integer`/`short`/`byte` as longs, `date`, `keyword` with doc values; a text field, an unsupported type or a field without doc values is a refusal, an unmapped one is the script's own `No field found` failure.
- Params are numbers (int, long, double), strings and booleans, as `params.name`.
- `script_fields` and a `_script` sort of `type: number` take the same scripts, under the same switch: the script's number is the field's value or the sort key. A `script_fields` script that reads `_score` is refused as an expression is.
- The `script` query takes a Painless script (an object, or a string that is its source) and `boost`, under the same switch: it matches the documents the script returns `true` for. Off, it is refused as before. A script in another language is refused.
- `min`, `max`, `sum`, `avg`, `stats` and `value_count` take a `script` in place of a `field` (text, or an object with `source` and `params`), under the same switch: the values are what the script returns for each document, as doubles (`ValuesSource.Numeric.Script`), run by the engine's aggregation script. A `script` with a `field` (`_value` mapping), a stored script and any other aggregation's `script` are refused. The shard action's wire (the Java shell's) has no script field, so a scripted aggregation runs only where the request is parsed.
- Update and ingest scripts are other hooks, specified in [coordinator-update](../coordinator-update/SPEC.md) and [ingest-pipelines](../ingest-pipelines/SPEC.md).
- The engine's bounds (source 65,535 bytes, loop counter, call depth, memory per invocation) apply as ADR 0069 states.

## Acceptance criteria

- AC-1: with the switch off (the default) `lang: painless` is refused as before; the variable `OSS_SCRIPTING_PAINLESS_NATIVE_COMPILE` turns it on and rejects a value that is not a boolean.
- AC-2: a Painless script scores hit for hit like the same arithmetic in an expression.
- AC-3: a script may declare variables and read `_score`.
- AC-4: Painless-rejected source, an unmapped or text field, and a stored script are 400 with a stated reason.
- AC-6: a Painless `script_fields` script writes its number for each hit.
- AC-7: a Painless `_script` sort orders hits by its number.
- AC-8: a Painless `script` query matches the documents its script returns `true` for, alone and in a `bool` filter.
- AC-9: a metric aggregation over a Painless `script` reads each document's value, and the refusals above are 400 with a stated reason.
- AC-10: a metric's Painless `script` reads each document's value under a bucket aggregation (keyword and numeric `terms`, `histogram`, `filter`, `range`) as at the top level.
- AC-11: a `terms` over a Painless `script` with a `value_type` of `float` or `double` (what Dashboards sends for a number scripted field) buckets the script's values as `DoubleTerms`, sub-aggregations included; a script beside a `field`, another `value_type`, and a `value_type` beside a `field` are 400 as not supported yet. Its cost is the metric script's: the doc values the script reads, no request more.
- AC-12: a `terms` over a Painless `script` without a `value_type` or with `string` buckets each value as `String.valueOf` writes it (`StringTerms`), a value repeated in one document counting it once, a `null` element as the empty key and a `null` result as no value, ordered by count, key or sub-aggregation and cut at `size` as stock does, with sub-aggregations, at the top level and under a bucket. The engine counts each distinct key by an id and keeps every key, as `MapStringTermsAggregator` does; the shard writes the keys back and keeps the best `shard_size`. Each shard search counts its own keys and holds at most 1 MiB of distinct keys and 8,192 of them (1,024 when the `terms` has sub-aggregations, whose states each key holds until the cut); past the count it fails with `too_many_buckets_exception`, past the bytes with a stated reason. It reserves the keys' bound up front, and its sub-aggregations' states for as many keys as the shard has documents, up to that count. `min_doc_count` 0 with any script, a number one included, is 400 as not supported yet, since a script names no field whose values would make the empty buckets. No request more than the same `terms` with a `value_type` of `double`.
- AC-5: a Painless script costs the same object-store requests as the same search with an expression.

## Tests

AC-1: `crates/node/src/boot/config/tests/switches.rs`, `painless_is_served_only_while_the_switch_is_on` in `crates/reader/src/dsl/queries/script_switch_tests.rs`, and `what_is_not_served_is_refused` in `crates/node/tests/it/function_score_script.rs` (switch off). AC-2 to AC-5: `crates/node/tests/script_score_painless.rs`, a process of its own because the switch is process-wide; AC-11 and AC-12: `crates/node/tests/script_terms_painless.rs`, for the same reason, and the reader's `script_keys` tests.

## S3 request budget

Unchanged: the source compiles in memory; doc values are read as for any scored search.

## Switch

`serverless.scripting.painless.native_compile` (registered as a node setting, `crates/node/src/painless_setting.rs`, covered by `the_nodes_settings_form_a_valid_registry`), default off, until the bounds of ADR 0069 (AC-4 to AC-7 of painless-front-end) hold on the node.

## Risks

A script the front end compiles that the runtime answers differently from Painless: `Spec::check` refuses what the corpus does not show equal, and the corpus floor is held in lucene-rust.
