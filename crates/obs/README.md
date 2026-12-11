# oss-obs

The request context, W3C trace context and structured logs every crate shares.

## Owns
The thread-local request context (trace id, opaque id, tenant), the `traceparent` codec, id generation, and the JSON log writer with its level-checked macros. Spec: [docs/specs/request-tracing](../../docs/specs/request-tracing/SPEC.md), ADR 0206.

## Depends on
Nothing, not even another workspace crate.

## Entry points
`src/lib.rs`; `context::current`, `context::scope`, `log::render`, the `error!`, `warn!`, `info!` and `debug!` macros.
