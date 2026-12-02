# Query: template

## Serves

Query DSL breadth against the Java shell, which runs core's whole DSL; invariant I-13 (REST matches OpenSearch); ADR 0004 (bounded memory); the S3 cost rules.

## Change

`oss-reader` reads the `template` query (`crates/reader/src/dsl/queries/template_query.rs`), ported from `TemplateQueryBuilder.fromXContent` and `doRewrite` at OpenSearch 3.10.0. OpenSearch rewrites a template into the query it holds on the coordinator, filling its `"${name}"` placeholders from the context variables a search pipeline's processors set (`oversample` sets `original_size`; the ML inference processor sets others), or leaving them as written when there are none. Here a template without placeholders is parsed as the query it holds, where it is read, as a `wrapper` is; one with a placeholder is refused, since whether Java fills it depends on the pipeline. It was refused as not supported.

## Acceptance criteria

- AC-1: a template without placeholders parses to exactly the query it holds, anywhere a query goes (inside `bool`, holding a compound query, with a `_name`, inside another template); `${` inside a string, not at its start, is no placeholder.
- AC-2: refused with Java's messages: an empty template ("Template string cannot be empty. A valid template must be provided."); a held query that does not parse (an unknown query, two queries in one object), as `illegal_argument_exception` "Failed to rewrite template query: <the template as compact JSON>" caused by the parse's own failure; a template that is not an object, as any query that does not start with an object. Not wrapped, as Java does not wrap them: a nested template's own rewrite failure, and this node's own refusals. Refused as not supported: a string or key that starts with `${`.

## Test plan

AC-1 and AC-2 by `crates/reader/src/dsl/queries/template_query_tests.rs`. Red before the query was dispatched: both tests failed.

## S3 request budget

None: parsing only. Idle: 0.

## Switch

None: a query refused before is now answered as OpenSearch answers it with no context variables.

## Risks

Memory: the held query is parsed from the body's recording, as any query; the JSON written back exists only on the error path and is as long as the template.

Differs from OpenSearch:
- A placeholder is refused, where Java fills it from the pipeline's context variables, refuses it as "Variable not found" when they lack it, or leaves it as written when there are none.
- Java parses the held query from the template rewritten through a `HashMap` at every level and numbers parsed as `double`: its key order, a repeated setting's last value (`range` with `gt` and `gte`), decimal precision and the order of fields in messages can differ from the body's, which is what this node parses. The JSON in the rewrite failure keeps the body's key order and numbers as written (`2.50` where Java writes `2.5`), and the cause's line and column point into the body, where Java's point into the rewritten string.
- Java rewrites a template only on the coordinator and refuses it elsewhere; a template in a document-level security role query or a learning-to-rank feature query, which are built on the shard, is parsed here as its held query.
- The held query is parsed where the template is read, so its failure comes before one later in the body that Java, which rewrites after the whole body is read, reports first.
