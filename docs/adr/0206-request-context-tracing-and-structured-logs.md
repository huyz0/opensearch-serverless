# 0206: One request context carries trace, opaque id, tenant, node and shard; spans export over OTLP; logs are JSON fields

**Status:** Accepted (2026-12-11) by a majority of three independent reviews, each briefed with the options and not the conclusion. All three chose context in the existing thread-context headers, a minted trace id per request, and a bounded drop-on-full export queue. One preferred the `tracing` facade for the log macros; two (the first and the tie-break) chose the in-house crate, because the context is already thread-local, the in-house form needs no new dependency (`tracing-subscriber` and four more crates) and bounds memory exactly. All three advised a first PR of context and log fields only, which is the slice order below.

## Context

There is no tracing and no structured logging. About 550 `eprintln!` sites concatenate text, so a log cannot be filtered by `X-Opaque-Id`, node or shard. A request that crosses nodes (the writer freshness check, the tail fetch, the Java to Rust shard call) cannot be followed, and Query Insights records cannot link to it. The transport frame already carries the sender's thread-context headers as a string map, as stock does.

## Decision

- **A new leaf crate `oss-obs` (layer 0, no dependencies)** holds the context, the `traceparent` codec, spans, the ring, the exporter queue and the log writer. Every crate may depend on it; it depends on none.
- **The context** (`trace_id`, parent span id, `sampled`, `opaque_id`, `tenant`) is set once at the edge, held thread-local (the server is one thread per connection) and restored on scope exit. A trace id is minted for every request (16 bytes from a per-thread generator) so records can always link; only spans are conditional.
- **Propagation** rides the existing thread-context headers: `traceparent`, `x-opaque-id`, `x-oss-tenant`. No frame change, so Java nodes ignore them and a Java-origin frame gets a fresh id.
- **Spans** are recorded for sampled requests (children) and, for any request at least `serverless.tracing.slow_millis` long, as a root span in a bounded local ring. `GET /_trace/{id}` reads the ring. Nothing is written to S3 or an index.
- **Export** is OTLP/HTTP JSON to a collector sidecar through a bounded batch queue that drops on full and counts drops; the request never waits. Head sampling; a request arriving with a sampled `traceparent` is always traced.
- **Settings** are persisted cluster settings under `serverless.tracing.*`, dynamic. Tracing is off by default and costs the header parse only.
- **Logs** are one JSON object per line, written through macros that check the level before formatting, with the context and node as fields and `shard`, `index` as explicit fields. A check bans `eprintln!`/`println!` in shipped code.

## Refused

- **The `tracing` crate with a JSON subscriber.** Mature, but its span context is task-oriented, it adds a large dependency tree, and the spans we need cross a socket, not a function boundary. Our need is a context, a field writer and a bounded queue.
- **The `opentelemetry` SDK.** Heavy tree (tonic, prost or reqwest) for one POST of JSON; the codec is small.
- **Spans written to S3 or an index.** A PUT per span or per batch breaks the request-cost rule.
- **A trace id only when sampled.** Insights records could not link for unsampled requests.
- **An environment variable for any of it.** Settings rule.

## Consequences

- Every log site migrates over several PRs; the lint holds the line once the bulk is done, with an allowance list that only shrinks.
- A Java node in the path breaks the chain: legs it serves carry no span until the Java shell is patched (separate repo).
- A thread hand-off (a worker pool) must carry the context explicitly; `context::capture()` and `scope()` do that.
