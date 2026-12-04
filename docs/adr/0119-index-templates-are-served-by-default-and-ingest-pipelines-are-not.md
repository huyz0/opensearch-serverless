# 0119: Index templates are served by default; ingest pipelines are not

**Status:** Accepted after two independent reviews, 2026-12-04. The subagents were briefed with the code and the measured request counts, not the author's choice. Both said yes to default-on for both features on the request figures. A concurrency test then showed that ingest pipelines hold request-pool memory on every write, so the decision is yes for templates and not yet for pipelines.

## Context

Logstash, Beats and opensearch-py setup scripts install index templates and ingest pipelines on first connect; both were off, so those calls answered 400. [boot-templates-ingest](../specs/boot-templates-ingest/SPEC.md) held them off until their cost was measured.

## Decision

1. `OSS_INDEX_TEMPLATES` defaults to `true`. Measured: a create with none stored costs one marker GET more, nothing else, no LIST, no timer, no reserved memory.
2. `OSS_INGEST_PIPELINES` stays `false`. With it on, every write that is not a delete reserves the run's two buffers (about 3.4 MiB) from the request-body pool for its whole request, named pipeline or not, because an index's default or final pipeline may run. 64 concurrent small writes then asked for 207 MB against a 204.7 MB pool and got 429.
3. Turning pipelines on by default needs the reservation made lazy (only for a request that names a pipeline or whose index has a default or final one). Until then the switch is the answer.

## Consequences

- Stock tooling can install templates out of the box; pipeline installs still need `OSS_INGEST_PIPELINES=true`.
- A create pays one GET more; `OSS_INDEX_TEMPLATES=false` removes it.
