# Query: template

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules.

## Change

`oss-reader` reads the `template` query (`crates/reader/src/dsl/queries/template_query.rs`), ported from `TemplateQueryBuilder.fromXContent` and `doRewrite` at OpenSearch 3.10.0. OpenSearch rewrites a template into the query it holds on the coordinator, filling its `"${name}"` placeholders from the context variables a search pipeline's processors set (the ML inference request processor). No processor here sets them, so, as in Java with none, the held query is parsed as written, where the template is read, as a `wrapper` is. It was refused as not supported.

## Acceptance criteria

- AC-1: a template parses to exactly the query it holds, anywhere a query goes (inside `bool`, holding a compound query, with a `_name`), its placeholders left as written.
- AC-2: refused with Java's messages: an empty template ("Template string cannot be empty. A valid template must be provided."); a held query that does not parse (an unknown query, two queries in one object), as `illegal_argument_exception` "Failed to rewrite template query: <the template as compact JSON>" caused by the parse's own failure; a template that is not an object, as any query that does not start with an object.

## Test plan

AC-1 and AC-2 by `crates/reader/src/dsl/queries/template_query_tests.rs`. Red before the query was dispatched: both tests failed.

## S3 request budget

None: parsing only. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it with no context variables.

## Risks

Memory: the held query is parsed from the body's recording, as any query; the JSON written back exists only on the error path and is as long as the template.

Differs from OpenSearch:
- Context variables are never filled: no processor here sets them, so a pipeline that would fill a placeholder in Java leaves it as written here.
- The JSON in the rewrite failure keeps the body's key order and numbers as written (`2.50`), where Java writes a `HashMap`'s order and the parsed number (`2.5`).
- The held query is parsed where the template is read, so its failure comes before one later in the body that Java, which rewrites after the whole body is read, reports first.
