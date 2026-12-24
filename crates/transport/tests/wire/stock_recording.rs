//! Frames a real stock 3.10.0 cluster sent between its nodes
//! (`fixtures/stock-3.10.0/`, recorded by `scripts/stock-rig`) read through
//! the frame decoder, and an uncompressed one re-encodes byte for byte.

use oss_testkit::stock_fixtures::{FixtureSet, Kind};
use oss_transport::frame::{self, FrameMeta};
use oss_transport::handshake::TCP_HANDSHAKE_ACTION;
use oss_transport::version::WireVersion;

const MAX: usize = 64 << 20;

#[test]
fn every_recorded_stock_frame_decodes_and_re_encodes() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut decoded = 0;
    for entry in set.entries() {
        let bytes = set.bytes(entry).unwrap();
        let what = &entry.file;
        let frame = frame::decode(&bytes, MAX).unwrap_or_else(|e| panic!("{what}: {e}"));
        let header = frame.header;
        assert_eq!(header.request_id, entry.request_id, "{what}");
        assert_eq!(header.status.0, entry.status, "{what}");
        assert_eq!(header.version.id(), entry.version, "{what}");
        assert_eq!(
            header.status.is_request(),
            entry.kind == Kind::Request,
            "{what}"
        );
        assert_eq!(
            header.status.is_error(),
            entry.kind == Kind::Error,
            "{what}"
        );
        if entry.kind == Kind::Request {
            assert_eq!(frame.variable.action, entry.action, "{what}");
        }
        // Both frames of a TCP handshake carry the minimum compatible version
        // (Java answers in the version it was asked in); every other frame
        // the sender's own.
        let expected = if entry.action == TCP_HANDSHAKE_ACTION {
            WireVersion::MIN_COMPAT
        } else {
            WireVersion::SHELL
        };
        assert_eq!(header.version, expected, "{what}");
        if !entry.compressed {
            let mut again = Vec::new();
            let meta = FrameMeta {
                request_id: header.request_id,
                status: header.status,
                version: header.version,
            };
            frame::encode(&mut again, MAX, meta, &frame.variable, |out| {
                out.bytes(&frame.message)
            })
            .unwrap();
            assert_eq!(again, bytes, "{what} re-encodes byte for byte");
        }
        decoded += 1;
    }
    assert!(decoded > 100, "only {decoded} frames recorded");
    // The actions the stock-mode slices decode are in the recording.
    for action in [
        "internal:cluster/coordination/publish_state",
        "internal:cluster/coordination/commit_state",
        "internal:cluster/coordination/join",
        "internal:coordination/fault_detection/follower_check",
        "indices:data/write/bulk[s][r]",
        "indices:data/read/search[phase/query]",
        "indices:data/read/search[phase/fetch/id]",
        "indices:data/read/get[s]",
        "indices:admin/create",
    ] {
        let request = set
            .frames(action, Kind::Request)
            .next()
            .unwrap_or_else(|| panic!("no {action} in the recording"));
        assert!(set.response_to(request).is_some(), "{action} has no answer");
    }
}
