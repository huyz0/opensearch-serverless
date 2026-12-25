//! The shard started reports and the replica store listing a real stock
//! 3.10.0 cluster sent between its nodes (`fixtures/stock-3.10.0/three-nodes`,
//! recorded by `scripts/stock-rig`), read through these codecs and written
//! back byte for byte.

use oss_stock_wire::cluster_shard::{StartedShardEntry, actions as shard_actions};
use oss_stock_wire::gateway::{
    BatchRequest, NodeStoreFilesMetadataBatch, actions as gateway_actions,
};
use oss_testkit::stock_fixtures::{Entry, FixtureSet, Kind};
use oss_transport::frame;
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use super::{MAX, round_trip};

fn live_message(set: &FixtureSet, entry: &Entry) -> Vec<u8> {
    let bytes = set.bytes(entry).unwrap();
    let frame = frame::decode(&bytes, MAX).unwrap_or_else(|e| panic!("{}: {e}", entry.file));
    assert_eq!(frame.header.version, WireVersion::SHELL, "{}", entry.file);
    frame.message.into_owned()
}

#[test]
fn recorded_shard_started_reports_decode_and_are_answered_empty() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut reports = 0;
    for request in set.frames(shard_actions::STARTED, Kind::Request) {
        let message = live_message(&set, request);
        round_trip("started_entry", &message).unwrap_or_else(|e| panic!("{}: {e}", request.file));
        let entry = StartedShardEntry::read(&mut Input::new(&message)).unwrap();
        assert!(entry.primary_term >= 1, "{}", request.file);
        assert!(!entry.allocation_id.is_empty(), "{}", request.file);
        let answer = set.response_to(request).unwrap();
        assert_eq!(answer.kind, Kind::Response, "{}", answer.file);
        assert!(
            live_message(&set, answer).is_empty(),
            "{}: TransportResponse.Empty is no bytes",
            answer.file
        );
        reports += 1;
    }
    assert_eq!(reports, 7, "the recording's seven started reports");
}

#[test]
fn recorded_store_listings_decode_and_answer_what_was_asked() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut listings = 0;
    for request in set.frames(gateway_actions::SHARD_STORE_BATCH, Kind::Request) {
        let message = live_message(&set, request);
        round_trip("store_batch_request", &message)
            .unwrap_or_else(|e| panic!("{}: {e}", request.file));
        let asked = BatchRequest::read(&mut Input::new(&message)).unwrap();
        let answer = set.response_to(request).unwrap();
        let reply = live_message(&set, answer);
        round_trip("store_batch_response", &reply)
            .unwrap_or_else(|e| panic!("{}: {e}", answer.file));
        let answered = NodeStoreFilesMetadataBatch::read(&mut Input::new(&reply)).unwrap();
        let mut asked: Vec<_> = asked.shards.into_iter().map(|(s, _)| s).collect();
        let mut got: Vec<_> = answered.shards.iter().map(|(s, _)| s.clone()).collect();
        asked.sort_by_key(|s| s.id);
        got.sort_by_key(|s| s.id);
        assert_eq!(got, asked, "{}", answer.file);
        listings += 1;
    }
    assert_eq!(listings, 1, "the recording's one replica store listing");
}
