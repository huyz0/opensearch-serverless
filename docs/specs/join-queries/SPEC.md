# Queries: has_child, has_parent

## Serves

Query DSL breadth against the Java shell, which ships the `parent-join` module; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules. Builds on [field-join](../field-join/SPEC.md).

## Change

`oss-reader` serves `has_child` and `has_parent` (`crates/search/src/dsl/queries/has_join.rs`), ported from `HasChildQueryBuilder` and `HasParentQueryBuilder` (modules/parent-join) at OpenSearch 3.10.0:

- `has_child` takes `type`, `query`, `score_mode` (`none`, `avg`, `max`, `sum`, `min`; default `none`), `min_children` (default 1), `max_children` (default unbounded), `ignore_unmapped`, `boost` and `_name`. `has_parent` takes `parent_type`, `query`, `score` (default false), `ignore_unmapped`, `boost` and `_name`.
- Each builds the engine's late join, as Java's `LateParsingQuery` does: `has_child` joins the inner query's documents of the child relation to the parents by the parent-id field `<join>#<parent>`; `has_parent` joins the inner query's parents to their children of any relation, constant-scored, and scores them with the parent's score under `score: true`.
- The search resolves each late join against its segments before it runs (`crates/search/src/search_join.rs`): a global-ordinals join over the parent-id field, mapped across segments by the reader's cached global ordinals of that field.

## Acceptance criteria

- AC-1: both queries are parsed as Java parses them: defaults, a string or number for each value, and Java's messages for a missing type or query, a negative or inverted `min_children` and `max_children`, and an unknown key.
- AC-2: `has_child` joins the child relation's matches to `<join>#<parent>`, `has_parent` the parent relation's matches to any of its children, with the score mode asked for. With no join field, or a type that is not a child (`has_child`) or not a parent (`has_parent`), the query is refused with Java's messages, or matches nothing under `ignore_unmapped: true`.
- AC-3: over a shard of two segments, `has_child` matches each parent with at least `min_children` and at most `max_children` matching children, scored 1 (`none`) or the `max`, `sum`, `avg` or `min` of its children's scores, times `boost`; it composes inside a `bool`.
- AC-4: `has_parent` matches each child whose parent matches, scored 1, or the parent's score under `score: true`. A named join reports its name in each hit's `matched_queries`.
- AC-5: a search reserves, before it runs, the most each join holds: a bit for each global ordinal of the parent-id field, a double for its score unless the mode is `none`, and an int for its count under `avg` or a `min_children` or `max_children` bound, with the shard's document count bounding the ordinals. A named join counts again, for the copy its matched queries resolve.

## Test plan

AC-1 and AC-2 by `crates/search/src/dsl/queries/has_join_tests.rs`; AC-3 and AC-4 by `crates/node/tests/it/join_queries.rs`; AC-5 by `crates/search/src/search_join_tests.rs`. Red before its code: the queries were unknown; without the resolution step the end-to-end test fails with the engine's `LateParsingQuery must be resolved` error.

## S3 request budget

None: the join reads the postings and sorted doc values of segments the search already opened. Global ordinals are built in memory once per reader and cached. Idle: 0.

## Switch

None: queries that were refused are now served as OpenSearch serves them.

## Risks

Memory: the join holds up to a bit, a double and an int per global ordinal of the parent-id field (one per parent in the shard), reserved before the search (AC-5), and the global ordinals map, cached on the reader as an aggregation on the field would cache it.

Differs from OpenSearch:
- `inner_hits` on either query is refused as unsupported.
- A join inside `function_score`, `script_score` or a `nested` query is refused with a 400 `illegal_argument_exception` (`a join inside a FunctionScore cannot be resolved`): the engine resolves joins only under `bool`, `constant_score`, `dis_max` and `boost`.
- A join inside `post_filter`, a `filter` or `filters` aggregation, a rescore or `_explain` is not resolved, and the shard fails with the engine's message. A named join (`_name`) anywhere in the query, post filter or rescores is resolved while its matches are scored.
- `index.allow_expensive_queries` is not read: the reader has no such setting.
- A join field on an index with `routing_partition_size` is still accepted; Java refuses it at index creation, where children could otherwise land on a shard other than their parent's. The check belongs to index creation, outside this slice.
