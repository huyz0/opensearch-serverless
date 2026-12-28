//! oss-edge's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 13 linked 13 times.

mod client_cert;
mod grpc;
mod grpc_stream;
mod h2c;
mod h2c_disconnect;
mod h2c_drops;
mod h3;
mod h3_bodies;
mod h3_latency;
mod h3_limits;
mod preface;
mod reload;
#[path = "../support/mod.rs"]
mod support;
mod tls;
