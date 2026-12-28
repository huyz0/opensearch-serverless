//! The stock index engine, ported from OpenSearch 3.10.0 for a Rust node in
//! a stock cluster (ADR 0218): the [`translog`], in the file format a Java
//! node reads and writes; [`seqno`], sequence numbers; and [`engine`], one
//! shard on a local directory composing them with the shared shard engine
//! (`oss-shard-engine`). No node wiring, no object store: the translog
//! writes to a local directory through the [`translog::TranslogDisk`] seam.

pub mod engine;
pub mod recovery;
pub mod seqno;
pub mod translog;
