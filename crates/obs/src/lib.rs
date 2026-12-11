//! The request context, W3C trace context and structured logs (ADR 0206).

pub mod context;
mod ids;
pub mod log;
pub mod trace;

pub use context::RequestContext;
pub use trace::{SpanId, TraceId, Traceparent};
