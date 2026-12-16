# 0210: Insights find a search by its trace id with a filter only

**Status:** Accepted after two independent reviews (2026-12-11), briefed with the diff and not the conclusion; their findings and the fixes are in the pull request.

## Context

Tracing gives each request a trace id ([request context](0206-request-context-tracing-and-structured-logs.md)); query insights ([ADR 0206](0206-a-node-keeps-its-slowest-recent-searches-in-bounded-windows.md), [0207](0207-cluster-wide-top-queries-ask-each-node-once-on-demand.md), [0208](0208-live-queries-are-a-bounded-table-of-searches-running-now.md)) list searches. An operator needs to move between them.

## Decision

- A record and a live entry carry the trace id as text; the routes filter by it on each node before the cut.
- The id is never a key, a group or a metric label: every trace id is unique, so any state keyed by it would be unbounded.
- The internal call appends the filter to its request; a reader that finds no more bytes reads an empty filter.

## Refused

- Grouping by trace id: a group per request.
- A new action for the filter: one more handler and one more signed lane for a string.

## Consequences

- An earlier-build peer ignores the filter; the node asked drops its records of other traces.
- The spans of the trace are served by the tracing feature, node by node.
