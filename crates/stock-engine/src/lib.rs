//! The stock index engine's pure parts, ported from OpenSearch 3.10.0 for a
//! Rust node in a stock cluster (ADR 0218): the [`translog`], in
//! the file format a Java node reads and writes, and [`seqno`], sequence
//! numbers. No Lucene, no node wiring, no object store: the translog writes
//! to a local directory through the [`translog::TranslogDisk`] seam.

pub mod seqno;
pub mod translog;
