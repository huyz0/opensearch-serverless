//! Measurement 4 of docs/specs/ebs-quorum-measure: cross-AZ bytes. Each
//! peer call of measurement 1's loads, a takeover and a recovery is
//! encoded as the transport sends it (frame headers, the signed MAC
//! header, the message) and its answer likewise; the bytes a write are
//! set against the S3 PUTs the quorum log saves. Ignored: run by hand in
//! release, numbers provisional (TCP and TLS overhead not counted).
//!
//! `cargo test --release -p oss-writer --test it
//! quorum_log::measure::bytes -- --ignored --nocapture`, with
//! `QUORUM_MEASURE_{SECS,WRITERS,RECORD_BYTES,THINK_US}` to narrow.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_writer::log::NodeLogCommitter;
use oss_writer::log::quorum::QuorumConfig;

use super::super::rig::*;
use super::takeover::Case;
use super::{drive, list, secs};
use crate::common::committer::{Admission, rec, shard, window};
use crate::common::emulated;

/// The peers' round trip in these runs (bytes do not depend on it, the
/// number of appends a second does).
const RTT: Duration = Duration::from_millis(2);

/// Prices assumed (AWS us-east-1 list prices, read 2026-12-09): an S3
/// Standard PUT at $0.005 per 1,000, and data between availability zones
/// at $0.01 a GB on each side, so $0.02 a GB moved.
const PUT_DOLLARS: f64 = 0.005 / 1000.0;
const CROSS_AZ_DOLLARS_PER_BYTE: f64 = 0.02 / 1e9;

/// PUTs a second the S3 log makes on a busy node: one a 100 ms window,
/// the smallest `serverless.wal.node_log.window_millis` allows.
const S3_PUTS_PER_SEC: f64 = 10.0;

/// Prints a take's or close's peer calls: seals, reads and recovered runs,
/// with request and answer bytes, against `journal` bytes when given.
pub(super) fn print_take(name: &str, wire: &Wire, journal: u64) {
    let mut total = 0u64;
    let parts: Vec<String> = [
        ("seal", Kind::Seal),
        ("read", Kind::Read),
        ("recover", Kind::Recover),
    ]
    .into_iter()
    .map(|(what, kind)| {
        let (calls, request, answer) = wire.tally(kind).get();
        total = total.saturating_add(request).saturating_add(answer);
        let each = |b: u64| b.checked_div(calls).unwrap_or(0);
        format!(
            "{what} {calls} calls {:.3} MB out {:.3} MB back ({} B out {} B back a call)",
            request as f64 / 1e6,
            answer as f64 / 1e6,
            each(request),
            each(answer)
        )
    })
    .collect();
    let against = if journal > 0 {
        format!(
            ", {:.2}x the writer journal ({:.1} MB)",
            total as f64 / journal as f64,
            journal as f64 / 1e6
        )
    } else {
        String::new()
    };
    println!(
        "wire {name:<24} {}; total {:.3} MB{against}",
        parts.join(", "),
        total as f64 / 1e6
    );
}

/// One write load, peers at `RTT`, every append and its answer encoded.
fn write(writers: u32, record_bytes: usize, think: u64) {
    let r = rig(QuorumConfig {
        window: Duration::ZERO,
        ack_timeout: QuorumConfig::default().ack_timeout,
        ..config()
    });
    for peer in ["a2", "b1", "b2", "c1"] {
        r.link.set(peer, Mode::Jittered(RTT));
    }
    let (store, node_log) = emulated();
    let link = Arc::clone(&r.link);
    let committer = Arc::new(NodeLogCommitter::quorum(
        node_log,
        r.log,
        Box::new(Arc::new(Admission::default())),
        window(100),
    ));
    committer.commit(&shard(0), 1, &[rec("warm", 1)]).unwrap();
    let wire = Arc::new(Wire::default());
    *link.wire.lock().unwrap() = Some(Arc::clone(&wire));
    let load = drive(&committer, writers, record_bytes, think, secs());
    *link.wire.lock().unwrap() = None;
    assert_eq!(store.meter().total(), 0, "a quorum run made S3 requests");
    let (calls, request, answer) = wire.tally(Kind::Append).get();
    let acks = load.acks().max(1) as f64;
    let per_ack = |b: u64| b as f64 / acks;
    let wire_per_sec = (request.saturating_add(answer)) as f64 / load.secs;
    // Bytes on the wire for each byte of record written, both peers.
    let ratio = (request.saturating_add(answer)) as f64 / (acks * record_bytes as f64);
    // The record bytes a second at which the cross-AZ cost equals the S3
    // PUTs saved.
    let break_even = S3_PUTS_PER_SEC * PUT_DOLLARS / (ratio * CROSS_AZ_DOLLARS_PER_BYTE);
    println!(
        "wire write w{writers} {record_bytes}B think {think}us  {:>8.0} acks/s {:>8.0} appends/s ({:.2} a ack, both peers)  out {:>8.1} B/ack back {:>5.1} B/ack  {:>7.2} wire B a record B  {:>7.2} MB/s cross-AZ  $/s quorum {:.2e} vs S3 PUTs saved {:.2e}  break-even {:.2} MB/s of records  failed {}",
        acks / load.secs,
        calls as f64 / load.secs,
        calls as f64 / acks,
        per_ack(request),
        per_ack(answer),
        ratio,
        wire_per_sec / 1e6,
        wire_per_sec * CROSS_AZ_DOLLARS_PER_BYTE,
        S3_PUTS_PER_SEC * PUT_DOLLARS,
        break_even / 1e6,
        load.failed,
    );
}

/// Prints what one append carries besides its entries: the request and
/// answer frames of a run holding one empty entry.
fn per_call() {
    let wire = Wire::default();
    let empty: &[u8] = &[];
    wire.run(
        Kind::Append,
        &oss_quorum_log::Run {
            writer: "w",
            epoch: 3,
            incarnation: [7; 16],
            start: 0,
            first: 123_456,
            lac: Some(123_455),
            trim: 120_000,
            frames: &[empty],
        },
        &oss_quorum_log::RunAnswer {
            through: Some(123_456),
            refusal: None,
        },
    );
    let (_, request, answer) = wire.tally(Kind::Append).get();
    println!("wire per append, besides its entries: request {request} B, answer {answer} B");
}

#[test]
#[ignore = "a measurement, run by hand"]
fn cross_az_bytes() {
    per_call();
    let writers = list("QUORUM_MEASURE_WRITERS", &[1u32, 8, 64]);
    let sizes = list("QUORUM_MEASURE_RECORD_BYTES", &[200usize, 16384]);
    let thinks = list("QUORUM_MEASURE_THINK_US", &[0u64, 20_000]);
    for &w in &writers {
        for &size in &sizes {
            for &think in &thinks {
                write(w, size, think);
            }
        }
    }
    super::takeover::quorum(Case::Crash, RTT, 20_000, 8, true);
    super::takeover::quorum(Case::ZoneLost, RTT, 20_000, 8, true);
    super::recovery::run(1_000, 1_000, RTT, true);
}
