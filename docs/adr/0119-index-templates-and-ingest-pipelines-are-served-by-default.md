# 0119: Index templates and ingest pipelines are served by default

**Status:** Accepted after two independent reviews, 2026-12-04. The subagents were briefed with the code and the measured request counts, not the author's choice. Both said yes to default-on for both features. A concurrency test showed pipelines held request-pool memory on every write; the reservation is now lazy, so both land on.

## Context

Logstash, Beats and opensearch-py setup scripts install index templates and ingest pipelines on first connect; both were off, so those calls answered 400. [boot-templates-ingest](../specs/boot-templates-ingest/SPEC.md) held them off until their cost was measured.

## Decision

1. `OSS_INDEX_TEMPLATES` defaults to `true`. Measured: a create with none stored costs one marker GET more, nothing else, no LIST, no timer, no reserved memory.
2. `OSS_INGEST_PIPELINES` defaults to `true`. The run reserves its marker and document buffers (at most 1.4 MiB) from the request-body pool at its first read of the pipelines, which only a write naming a pipeline, or whose index has a default or final one, makes. A write that reads none holds nothing and costs no request; one that does costs two GETs (marker, document) once a request. A full pool fails that item with a 429.
3. Both stay switchable: `OSS_INGEST_PIPELINES=false` and `OSS_INDEX_TEMPLATES=false`.

## Consequences

- Stock tooling can install templates out of the box; pipeline installs work too.
- A create pays one GET more; `OSS_INDEX_TEMPLATES=false` removes it.
