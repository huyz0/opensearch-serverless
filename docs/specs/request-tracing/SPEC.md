# Request tracing and structured logging

## Serves

Huy's ask (2026-12-11): follow one request across nodes, link it to Query Insights live queries and top-N, and filter any log line by opaque id, trace, node and shard. Design: [ADR 0206](../../adr/0206-request-context-tracing-and-structured-logs.md). Settings rule: [principles](../../principles.md#settings).

## Change

A new leaf crate `oss-obs` holds the request context, the W3C `traceparent` codec, spans, the local trace ring, the OTLP batch exporter queue and the structured log writer. The edge sets the context once per request; the transport carries it in the thread-context headers of the frame (`traceparent`, `x-opaque-id`, `x-oss-tenant`); every log line emits it as JSON fields. Settings are persisted cluster settings (`serverless.tracing.*`, `serverless.log.level`).

Not changed: no span is written to S3 or an index; no request is added to any blob path; `request_breakdown.rs`, profile and the Insights records stay with their owner, who reads the trace id through `oss_obs::context::current()`.

## Acceptance criteria

Slice 1 (context and logs):
- AC-1: a `traceparent` header (version 00, 32-hex trace id, 16-hex parent id, flags) parses to a context and formats back to the same string; a malformed, all-zero or wrong-length value is ignored and a fresh trace id is minted.
- AC-2: every REST request has a context for its whole handler; its trace id is returned in a `traceparent` response header, and its opaque id in `x-opaque-id` as before.
- AC-3: the context is thread-local and restored on scope exit, including on panic; a nested scope restores the outer context.
- AC-4: a log line is one JSON object with `ts`, `level`, `msg`, `target`, `node`, and, when a context is set, `trace_id`, `opaque_id`, `tenant`; `shard` and `index` are explicit fields; values are JSON-escaped (control characters, quotes, invalid input never break the line).
- AC-5: with logging below a line's level, the line allocates nothing and formats nothing (counted by a test allocator-free path: the field closure is not called).

Slice 2 (transport and spans):
- AC-6: a transport request sent inside a context carries `traceparent` (parent = the sending span) and `x-opaque-id`; the receiving handler's context has the same trace id and opaque id, asserted over a real socket pair.
- AC-7: a Java-origin frame without these headers yields a fresh trace id; an unknown header is ignored.
- AC-8: a sampled request records a root span and one child span per cross-node leg (writer freshness check, tail fetch, shard call), each with `node`, start, duration, a `kind` of `server`, `client` or `internal`, and numeric attributes (the owner of the search-time tally attaches its io, queue and coordination split there).
- AC-9: an unsampled request records only a root span, and only into the local ring, and only when its duration is at least `serverless.tracing.slow_millis`.
- AC-10: `GET /_trace/{id}` returns the spans this node holds for that trace id (each node answers for itself), 404 when none, 400 for a malformed id; the ring is bounded by `serverless.tracing.ring_spans` and evicts the oldest.

Slice 3 (export and settings):
- AC-11: with `serverless.tracing.enabled` false (default), a request allocates no span and the exporter thread does not exist; cost is the header parse only.
- AC-12: spans reach an OTLP/HTTP collector as `ExportTraceServiceRequest` JSON batches on `/v1/traces`; the queue is bounded, a full queue drops the span and increments `oss_trace_spans_dropped_total`, and the request never waits on the exporter.
- AC-13: all settings are persisted cluster settings, dynamic, registered in the settings registry; no `OSS_*` env var is read.
- AC-14: head sampling takes the incoming sampled flag when a `traceparent` arrives and the configured rate otherwise; a rate of 0 samples only requests that arrive sampled.

Slice 4 (lint):
- AC-15: `scripts/check-structured-logs.py` fails on `println!`, `eprintln!` or `dbg!` in shipped code outside `main.rs`, `build.rs`, test code and the exempt standalone crates, with a planted violation in `scripts/selftest-checks.py` and a row in `docs/mechanical-gates.md`; `docs/principles.md` and `AGENTS.md` state the rule.

## Test plan

AC-1 and AC-3 are unit tests in `oss-obs`; AC-4 and AC-5 are unit tests on the writer with a capturing sink; AC-6 and AC-7 are an integration test over a real transport; AC-8 to AC-10 and AC-14 are node tests with a fake clock; AC-12 runs a local HTTP server as the collector. Each is written first and seen to fail.

## S3 request budget

Unchanged for every operation. No blob call is added; spans and the ring live in memory, the exporter talks to a collector, never to the bucket.

## Switch

`serverless.tracing.enabled`, default false, and `serverless.tracing.sample_per_million`, default 0. The context and the log fields are always on: their cost is a thread-local write and a 16-byte id per request, measured in slice 1 against the unchanged request path.

## Risks

A log call on a hot path that formats before checking its level; the macro checks the level first (AC-5). A stuck collector; the bounded queue drops (AC-12). Ring memory; bounded in spans, each span fixed-size apart from two short strings.
