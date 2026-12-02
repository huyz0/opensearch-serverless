# Query depth limit

## Serves

Availability: a node must not abort on a request. ADR 0004 (bounded memory). Found by a review of the span queries: nested queries overflowed the thread stack and aborted the process.

## Change

`parse_inner` (`crates/reader/src/dsl/query.rs`) refuses a query that starts more than `MAX_QUERY_DEPTH` (128) objects and arrays deep from the body's root, counting the containers around a `wrapper` that holds it. The refusal is a 400 `illegal_argument_exception`: "the query is nested [<depth>] objects and arrays deep, past this node's limit of [128]".

Measured before the change (debug test build, 2 MiB thread stack, parse, build and search): nested `bool`, `constant_score` and `span_first` answered at 100 levels and aborted the process between 100 and 200 levels, `span_first` while parsing at 150. The only bound was the tokenizer's JSON depth of 1,000.

## Acceptance criteria

- AC-1: on a thread with a 2 MiB stack, in the debug test build, the deepest query allowed of each compound kind (`bool`, `constant_score`, `dis_max`, `function_score`, `span_first`, `span_or`) is parsed, searched, highlighted and, where this node explains it, explained; one level deeper is refused with the message above.
- AC-2: a `wrapper`'s query counts the containers around the wrapper: a held query whose innermost clause starts at depth 128 is read, and one level deeper is refused.

## Test plan

AC-1 by `crates/reader/src/dsl/query_depth_tests.rs`; AC-2 by `a_held_query_counts_toward_the_query_depth_limit` in `crates/reader/src/dsl/queries/wrapper_tests.rs`. Red with the check disabled: the test of AC-1 failed on the first kind, whose too-deep query was answered.

## Decision

A fixed constant, checked at parse time, rather than growing the stack on demand (every recursive walker in the reader and the engine would need it, and one missed still aborts), larger thread stacks (moves the cliff) or a setting (raising it only re-enables the abort). Two independent reviews both chose the fixed constant; they differed on the bound (200 against 128), and the stricter, 128, was taken: it leaves at least twice the measured headroom for the kinds not measured, and matches the 128-group limit the query string parsers already have. If a new kind fails AC-1's test below 128, the constant is lowered, not the stack grown.

## S3 request budget

None: a parse-time check. No request added. Idle: 0.

## Switch

None: a safety bound like the 1 MiB body recording. OpenSearch has no such limit; it overflows its stack instead.

## Risks

A legitimate query nested past 42 levels of `bool` is refused (Elasticsearch's own default limit is 30 levels of `bool`). Aggregation nesting, `sort`, and other recursive structures outside the query DSL are not bounded by this check; they remain bounded only by the JSON depth of 1,000. The frame sizes were measured in a debug build; release frames are smaller, so the debug test is the stricter.
