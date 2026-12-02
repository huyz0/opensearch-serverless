# Query depth limit

## Serves

Availability: a node must not abort on a request. ADR 0004 (bounded memory). Found by a review of the span queries: nested queries overflowed the thread stack and aborted the process.

## Change

`check_depth` (`crates/reader/src/dsl/query.rs`), called by `parse_inner`, by the `intervals` rule parser (whose rules nest without `parse_inner`) and, through `check_depth_of` with its own message, by the aggregations parser before it reads sub-aggregations, refuses a query or rule that starts more than `MAX_QUERY_DEPTH` (128) objects and arrays deep from the body's root, counting the containers around a `wrapper` that holds it. The refusal is a 400 `illegal_argument_exception`: "the query is nested [<depth>] objects and arrays deep, past this node's limit of [128]"; a parent that wraps a field's failure, as Java wraps it (`bool`: `x_content_parse_exception` "[bool] failed to parse field [must]"), carries it as the cause.

Measured before the change (debug test build, 2 MiB thread stack, parse, build and search): nested `bool`, `constant_score` and `span_first` answered at 100 levels and aborted the process between 100 and 200 levels, `span_first` while parsing at 150. The only bound was the tokenizer's JSON depth of 1,000.

## Acceptance criteria

- AC-1: on a thread with a 2 MiB stack, in the debug test build, the deepest query allowed of each compound kind (`bool` with clauses in an array and as an object, `constant_score`, `dis_max`, `function_score`, `span_first`, `span_or`, and `intervals` rules nested in `all_of` and `any_of`) is parsed, searched and, where this node serves it, highlighted and explained; one level deeper is refused with the message above.
- AC-2: a `wrapper`'s query counts the containers around the wrapper: a held query whose innermost clause starts at depth 128 is read, and one level deeper is refused.
- AC-3: an `aggs` object that starts more than 128 objects and arrays deep is refused with "the aggregations object is nested [<depth>] objects and arrays deep, past this node's limit of [128]" before its sub-aggregations are parsed, so a chain of any depth the tokenizer allows (400 levels here) is refused on a 2 MiB stack; a chain within the depth limit but deeper than four levels of aggregations is refused, as before, with "aggregations nested more than 3 levels".

## Test plan

AC-1 by `crates/reader/src/dsl/query_depth_tests.rs`; AC-2 by `a_held_query_counts_toward_the_query_depth_limit` in `crates/reader/src/dsl/queries/wrapper_tests.rs`; AC-3 by `deep_aggregations_are_refused_without_overflowing_the_stack` in `query_depth_tests.rs` (red with the aggregations check disabled). Red with the check disabled: the test of AC-1 failed on the first kind, whose too-deep query was answered; with only the `intervals` check disabled, it failed on `intervals all_of`.

## Decision

A fixed constant, checked at parse time, rather than growing the stack on demand (every recursive walker in the reader and the engine would need it, and one missed still aborts), larger thread stacks (moves the cliff) or a setting (raising it only re-enables the abort). Two independent reviews both chose the fixed constant; they differed on the bound (200 against 128), and the stricter, 128, was taken: it leaves at least twice the measured headroom for the kinds not measured, and matches the 128-group limit the query string parsers already have. If a new kind fails AC-1's test below 128, the constant is lowered, not the stack grown.

## S3 request budget

None: a parse-time check. No request added. Idle: 0.

## Switch

None: a safety bound like the 1 MiB body recording. OpenSearch has no such limit; it overflows its stack instead.

## Risks

A legitimate query nested past 42 levels of `bool` with clauses in arrays is refused (Elasticsearch's own default limit is 30 levels of `bool`). Aggregation nesting was refused past four levels only after the whole chain was parsed, so a chain of 200 nested `global` aggregations aborted the process while parsing (measured in review, debug build); the aggregations parser now makes the same depth check before it recurses (AC-3). A query inside a filter aggregation counts the aggregation containers above it; running it under up to four levels of collectors at the deepest allowed query is not measured. Scripts (the Painless compiler) parse their source recursively and are outside this check. The frame sizes were measured in a debug build only; a release build was not measured.

Reviews: two independent code reviews. Both found that `intervals` rules nest without `parse_inner` (300 levels of `all_of` aborted the process): fixed with the same check and tested. One found the `bool` counts and the error type misstated (corrected here and in the compatibility table, and the object form of `bool` added to AC-1); one found the release-frame claim unmeasured (removed).
