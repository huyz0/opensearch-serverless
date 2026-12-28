//! chunkjson's integration tests, built as one test binary (ADR 0070): each file is
//! a module, and every test still runs as its own process under nextest. One
//! binary links once, where 9 linked 9 times.

#[path = "../common/mod.rs"]
mod common;
mod errors;
mod feed;
mod framing;
mod jackson;
mod jsontestsuite;
mod oracle;
mod read;
mod writer;
mod writer_calls;
