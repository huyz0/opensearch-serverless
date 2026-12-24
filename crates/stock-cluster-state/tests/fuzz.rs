//! Malformed input never panics: every truncation and many single-byte
//! corruptions of the recorded states and diffs decode to a value or to a
//! `StateError`. The quick tests cover every diff and the first and last
//! state; the ignored (slow, nightly) ones every fixture. A value decoded
//! from corrupt bytes also writes without a panic.

mod support;

use oss_stock_cluster_state::{ClusterState, ClusterStateDiff, WireCtx};
use oss_transport::stream::Output;
use oss_transport::version::WireVersion;

/// Decodes `bytes` as the kind `name` says, and writes back what decodes.
fn decode(name: &str, bytes: &[u8], ctx: &WireCtx<'_>) -> bool {
    let mut sink = Vec::new();
    let mut out = Output::new(&mut sink, 1 << 24);
    if name.starts_with("state-") {
        match ClusterState::from_bytes(bytes, ctx) {
            Ok(state) => {
                let _ = state.write(&mut out, ctx);
                true
            }
            Err(_) => false,
        }
    } else {
        match ClusterStateDiff::from_bytes(bytes, ctx) {
            Ok(diff) => {
                let _ = diff.write(&mut out, ctx);
                true
            }
            Err(_) => false,
        }
    }
}

/// The fixtures a quick run covers: every diff, the first and last state.
fn quick() -> Vec<(String, Vec<u8>)> {
    let mut out = support::recorded("");
    out.retain(|(name, _)| name.starts_with("diff-") || name == "state-1" || name == "state-16");
    out
}

fn truncations(fixtures: Vec<(String, Vec<u8>)>) {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for (name, bytes) in fixtures {
        for len in 0..bytes.len() {
            assert!(
                !decode(&name, &bytes[..len], &ctx),
                "{name} cut at {len} decoded"
            );
        }
    }
}

fn corruptions(fixtures: Vec<(String, Vec<u8>)>, masks: &[u8]) {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let mut refused = false;
    for (name, bytes) in fixtures {
        let mut copy = bytes.clone();
        for at in 0..bytes.len() {
            for mask in masks {
                copy[at] = bytes[at] ^ mask;
                if !decode(&name, &copy, &ctx) {
                    refused = true;
                }
            }
            copy[at] = bytes[at];
        }
    }
    assert!(refused);
}

#[test]
fn truncations_are_errors() {
    truncations(quick());
}

#[test]
fn single_byte_corruptions_decode_or_err() {
    corruptions(quick(), &[0xFF]);
}

#[test]
#[ignore = "slow"]
fn every_truncation_is_an_error() {
    truncations(support::recorded(""));
}

#[test]
#[ignore = "slow"]
fn every_single_byte_corruption_decodes_or_errs() {
    corruptions(support::recorded(""), &[0xFF, 0x80, 0x01]);
}

#[test]
fn trailing_bytes_are_refused() {
    let registry = support::registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for (name, mut bytes) in support::recorded("") {
        bytes.push(0);
        assert!(
            !decode(&name, &bytes, &ctx),
            "{name} with a trailing byte decoded"
        );
    }
}
