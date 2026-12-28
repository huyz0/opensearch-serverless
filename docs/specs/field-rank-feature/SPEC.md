# Field and query: rank_feature

## Serves

Query DSL breadth against the Java shell, which ships the `mapper-extras` module; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules.

## Change

`oss-doc` maps and indexes the `rank_feature` field type, ported from `RankFeatureFieldMapper` and `RankFeatureMetaFieldMapper` (modules/mapper-extras) at OpenSearch 3.10.0: the parameters `positive_score_impact` (default true, not updateable) and `meta`; a value read as `parser.floatValue()` (a number, or a string coerced with `Float.parseFloat`; `null` skipped); a second value for the same field in one document refused; `1 / value` indexed when `positive_score_impact` is false; and the value indexed as Lucene's `FeatureField("_feature", <full name>, value)`: one term, the field's full name, in the `_feature` field, at the frequency `floatToIntBits(value) >>> 15`. The field adds no field of its own and no `_field_names` term. Both the writer and the reader's overlay index through it.

`oss-reader` reads `rank_feature` fields from the mapping and serves the `rank_feature` query (`crates/reader/src/dsl/queries/rank_feature.rs`), ported from `RankFeatureQueryBuilder` at 3.10.0, over the engine's `FeatureQuery`: `saturation` (with or without a `pivot`; without, the pivot is the feature's mean value over the shard's reader), `log`, `sigmoid` and `linear`, with `boost` and `_name`. `exists` on a `rank_feature` field is a term query on `_feature`; a term-level query on it is refused as Java refuses it. Both were refused as not supported.

## Acceptance criteria

- AC-1: a mapping with a `rank_feature` field is accepted, written back with `positive_score_impact` only when set, and refuses an unknown parameter and an update of `positive_score_impact` with Java's messages.
- AC-2: a document's `rank_feature` value is indexed as one `_feature` term named after the field at `floatToIntBits(v) >>> 15` (of `1 / v` when `positive_score_impact` is false), for a number or a numeric string; `null` and `[]` index nothing; a second value, a non-numeric string, a boolean, a non-finite value and a value under `Float.MIN_NORMAL` are refused with Java's messages, wrapped in `failed to parse field [...] of type [rank_feature]`.
- AC-3: the `rank_feature` query parses each function with Java's defaults and refuses two functions, an unknown field and a missing `field` with Java's messages; it scores each document holding the feature by the function (saturation's default pivot being the feature's mean), times `boost`; refuses `log` on a field with `positive_score_impact: false`, and any field that is not a `rank_feature` with Java's message; an unmapped field matches nothing.
- AC-4: `exists` on a `rank_feature` field matches exactly the documents with a value; `term` on one is refused with "Queries on [rank_feature] fields are not supported".

## Test plan

AC-1 and AC-2 by `crates/doc/tests/it/rank_feature.rs`; AC-3 and AC-4 by `crates/reader/src/dsl/queries/rank_feature_tests.rs`. Each red before its code: the field type was refused as not supported, and the query too.

## S3 request budget

None: a document's postings grow by one term a `rank_feature` value, in the segment blob it is already in; the query reads the postings of one term in segments the search already opens. Idle: 0.

## Switch

None: a field type and a query refused before are now served as OpenSearch serves them.

## Risks

Memory: one posting a value, bounded by the document's bytes; the query holds one term.

Differs from OpenSearch:
- `rank_features` (the multi-feature type) and a `rank_feature` query on a feature of one stay refused.
- The saturation pivot is the mean over the shard's searcher, as Java's is over the shard's reader; the reader's overlay segments are part of it.
