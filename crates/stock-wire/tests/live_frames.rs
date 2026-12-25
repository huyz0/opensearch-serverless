//! The bulk and get messages a real stock 3.10.0 cluster sent between its
//! nodes (`fixtures/stock-3.10.0/three-nodes`, recorded by `scripts/stock-rig`)
//! read through these codecs, each written back byte for byte, and the values
//! read checked against what the other side of the exchange said.

use oss_stock_wire::Error;
use oss_stock_wire::bulk::{
    BulkShardRequest, BulkShardResponse, Concrete, ReplicaResponse, actions as bulk_actions,
};
use oss_stock_wire::get::{
    GetRequest, GetResult, MultiGetShardRequest, MultiGetShardResponse, actions as get_actions,
};
use oss_testkit::stock_fixtures::{Entry, FixtureSet, Kind};
use oss_transport::frame;
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

const MAX: usize = 64 << 20;

/// The actions this test replays; any other bulk or get data action in the
/// recording fails it rather than being skipped.
const ACTIONS: [&str; 4] = [
    bulk_actions::BULK_SHARD,
    bulk_actions::BULK_SHARD_REPLICA,
    get_actions::GET_SHARD,
    get_actions::MGET_SHARD,
];

/// A recorded message, read.
enum Decoded {
    BulkShard(BulkShardRequest),
    BulkReplica(Concrete<BulkShardRequest>),
    BulkShardResponse(BulkShardResponse),
    ReplicaResponse(ReplicaResponse),
    Get(GetRequest),
    GetResult(GetResult),
    MultiGet(MultiGetShardRequest),
    MultiGetResponse(MultiGetShardResponse),
}

/// Decodes a frame's message as `action`'s request or response, checks
/// nothing is left over and that it re-encodes to the same bytes.
fn decode(action: &str, kind: Kind, message: &[u8]) -> Result<Decoded, Error> {
    let mut input = Input::new(message);
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, MAX);
    let decoded = match (action, kind) {
        (bulk_actions::BULK_SHARD, Kind::Request) => {
            let request = BulkShardRequest::read(&mut input)?;
            request.write(&mut out)?;
            Decoded::BulkShard(request)
        }
        (bulk_actions::BULK_SHARD_REPLICA, Kind::Request) => {
            let concrete = BulkShardRequest::read_replica(&mut input)?;
            BulkShardRequest::write_concrete(&concrete, &mut out)?;
            Decoded::BulkReplica(concrete)
        }
        (bulk_actions::BULK_SHARD, Kind::Response) => {
            let response = BulkShardResponse::read(&mut input)?;
            response.write(&mut out)?;
            Decoded::BulkShardResponse(response)
        }
        (bulk_actions::BULK_SHARD_REPLICA, Kind::Response) => {
            let response = ReplicaResponse::read(&mut input)?;
            response.write(&mut out)?;
            Decoded::ReplicaResponse(response)
        }
        (get_actions::GET_SHARD, Kind::Request) => {
            let request = GetRequest::read(&mut input)?;
            request.write(&mut out)?;
            Decoded::Get(request)
        }
        (get_actions::GET_SHARD, Kind::Response) => {
            let result = GetResult::read(&mut input)?;
            result.write(&mut out)?;
            Decoded::GetResult(result)
        }
        (get_actions::MGET_SHARD, Kind::Request) => {
            let request = MultiGetShardRequest::read(&mut input)?;
            request.write(&mut out)?;
            Decoded::MultiGet(request)
        }
        (get_actions::MGET_SHARD, Kind::Response) => {
            let response = MultiGetShardResponse::read(&mut input)?;
            response.write(&mut out)?;
            Decoded::MultiGetResponse(response)
        }
        other => panic!("no codec for {other:?}"),
    };
    if input.remaining() != 0 {
        return Err(Error::malformed("a recorded message", "bytes left over"));
    }
    assert_eq!(buf, message, "re-encodes byte for byte");
    Ok(decoded)
}

/// Reads `entry`'s frame, which must be at the wire version the codecs speak,
/// and decodes its message.
fn read(set: &FixtureSet, entry: &Entry) -> Decoded {
    let bytes = set.bytes(entry).unwrap();
    let frame = frame::decode(&bytes, MAX).unwrap_or_else(|e| panic!("{}: {e}", entry.file));
    assert_eq!(frame.header.version, WireVersion::SHELL, "{}", entry.file);
    decode(&entry.action, entry.kind, &frame.message)
        .unwrap_or_else(|e| panic!("{}: {e}", entry.file))
}

fn is_bulk_or_get(action: &str) -> bool {
    action.starts_with("indices:data/write/bulk")
        || action.starts_with("indices:data/read/get")
        || action.starts_with("indices:data/read/mget")
}

#[test]
fn every_recorded_bulk_and_get_message_decodes_and_re_encodes() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    for entry in set.entries().iter().filter(|e| is_bulk_or_get(&e.action)) {
        assert_ne!(entry.kind, Kind::Error, "{} was refused", entry.file);
        read(&set, entry);
    }
    for action in ACTIONS {
        let requests = set.frames(action, Kind::Request).count();
        let responses = set.frames(action, Kind::Response).count();
        assert!(requests > 0, "no {action} in the recording");
        assert_eq!(requests, responses, "{action}: every request is answered");
    }
}

#[test]
fn recorded_answers_agree_with_their_requests() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut pinned = 0;
    for action in ACTIONS {
        for request in set.frames(action, Kind::Request) {
            let answer = set.response_to(request).unwrap();
            let what = &answer.file;
            match (read(&set, request), read(&set, answer)) {
                (Decoded::BulkShard(request), Decoded::BulkShardResponse(response)) => {
                    assert_eq!(response.items.len(), request.items.len(), "{what}");
                }
                (Decoded::BulkReplica(request), Decoded::ReplicaResponse(response)) => {
                    // The replica answers with the global checkpoint the
                    // primary sent it, and a local checkpoint at or past it.
                    let sent = request.replica.unwrap().global_checkpoint;
                    assert_eq!(response.global_checkpoint, sent, "{what}");
                    assert!(response.local_checkpoint >= 0, "{what}");
                    assert!(response.local_checkpoint >= sent, "{what}");
                }
                (Decoded::Get(request), Decoded::GetResult(result)) => {
                    assert_eq!(result.id, request.id, "{what}");
                    assert!(result.found.is_some(), "{what}");
                }
                (Decoded::MultiGet(request), Decoded::MultiGetResponse(response)) => {
                    let asked: Vec<_> = request
                        .items
                        .iter()
                        .map(|(at, item)| (*at, &item.id))
                        .collect();
                    let answered: Vec<_> = response
                        .items
                        .iter()
                        .map(|item| (item.location, &item.response.as_ref().unwrap().id))
                        .collect();
                    assert_eq!(answered, asked, "{what}");
                    let missing = response
                        .items
                        .iter()
                        .filter(|i| i.response.as_ref().is_some_and(|r| r.found.is_none()));
                    assert_eq!(
                        missing.count(),
                        1,
                        "{what}: the rig asks for one missing id"
                    );
                }
                _ => panic!("{what}: request and answer of different families"),
            }
            pinned += 1;
        }
    }
    assert_eq!(
        pinned, 11,
        "4 shard bulks, 5 replica bulks, a get and a multi-get"
    );
}
