# Queries: `wrapper` and `terms_set`

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory).

## Change

`oss-reader` parses and runs two queries it refused before (`crates/reader/src/dsl/queries/`):

- `wrapper` (`wrapper.rs`), ported from `WrapperQueryBuilder.fromXContent` and `doRewrite` at OpenSearch 3.10.0. Its `query` is base64 of a query; the reader decodes it and parses it in the wrapper's place, as OpenSearch's rewrite does, so the search runs the held query. Spring Data Elasticsearch sends its string queries this way. Before the held source is decoded, what it and its recording can take is reserved from the request body's pool through the parse's `Reserve` hook (`SearchSource::parse_reserving`, wired on `_search` in `crates/node/src/search_body.rs`) and given back once it is parsed; it is recorded within what is left of the request's recording limit (`Parser::remaining`) and at the depth the wrapper sits (`Recorder::nested`), so wrappers nested in wrappers never take more memory or stack than one body may. A parse with no hook (`_msearch`, templates, async search, the forwarded shard search) refuses a wrapper as not served there. The base64 is read as Jackson reads it: blanks between groups skipped, padding required.
- `terms_set` (`terms_set.rs`), ported from `TermsSetQueryBuilder.fromXContent`, its setters and `doToQuery`: a covering query over the field's term queries, each document needing at least its own number of them, read from `minimum_should_match_field` (the field's first value, as `FieldValuesSource` reads it; a null there is Java's "unknown token [VALUE_NULL]") or computed by `minimum_should_match_script` with `params.num_terms` added.

Not in this change: a held source in SMILE, YAML or CBOR (refused as not served; this node reads JSON bodies), a `minimum_should_match_field` of a decimal type (OpenSearch casts it to a long; refused until the engine reads one), a script minimum in a language other than Painless, and a script minimum on a node without native Painless (the script object is refused as `script` objects are there). A wrapper under field-level security was already refused by the view check (`crates/node/src/search_scope.rs` lists `wrapper` among the keys that can name fields unseen).

Messages: every parse and build refusal is OpenSearch's (build failures are wrapped in `query_shard_exception` by the shard, as `QueryShardContext.toQuery` wraps them), except a `query` that is not padded base64, which Jackson refuses with a `json_parse_exception` whose text this node does not reproduce: it answers a 400 `parsing_exception` "[wrapper] failed to decode [query] as base64".

## Acceptance criteria

- AC-1: a `wrapper` parses to exactly the query its source holds, alone, inside `bool` and inside another `wrapper`, and a failure inside the held query is the failure that query gives unwrapped.
- AC-2: `wrapper` refuses as `WrapperQueryBuilder` does: no field, a field other than `query`, a non-string `query`, an empty source, and a key after `query`; a source that is not base64 or not JSON is refused.
- AC-3: a held source is charged to the request's reservation before it is decoded and given back after (a refused reservation is the answer), is recorded within the request's remaining recording bytes and the remaining nesting depth (an exact fit parses, one byte or one level more is refused), and a parse with nothing to charge refuses the wrapper.
- AC-4: `terms_set` parses `terms`, `minimum_should_match_field`, `minimum_should_match_script`, `boost` and `_name`, and refuses as the builder does (an unknown token before or after the field, a null value, an unknown key, a script given as a string, both a field and a script).
- AC-5: `terms_set` builds `CoveringQuery(term queries, minimum)`; no terms match nothing; more than 1,024 terms is `too_many_clauses`; a missing minimum field, a text field, a field without doc values and no minimum at all each give OpenSearch's failure.
- AC-6: over a real index, `terms_set` matches exactly the documents a brute-force count says hold at least their minimum of the terms, for a field minimum and for a script minimum reading `params.num_terms`, `params` and `doc`; a document matching more terms scores higher.

## Test plan

AC-1 to AC-3 by `crates/reader/src/dsl/queries/wrapper_tests.rs` with a counting `Reserve`, and `tokens_tests.rs` for the depth and remaining counts (red before `wrapper` was dispatched: every case came back "the [wrapper] query is not supported"). AC-4 and AC-5 by `terms_set_tests.rs`'s parse and build tests, AC-6 by its search tests over an emulator-held index (`oss_testkit::index::Spec`), whose oracle counts each document's words.

## S3 request budget

Unchanged: both queries read the same segment files through the page cache by ranged GETs, once a page. `terms_set` with a field minimum reads that field's doc values, as a sort on it would. LIST 0, HEAD 0, PUT 0. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it, with no downside to measure. A script minimum follows the existing native Painless switch.

## Risks

The engine's `CoveringQuery` must agree with Lucene's (match and score); the search tests check matches against a brute-force count and the score order, not recorded Java scores. No stock recording exists for either query yet.
