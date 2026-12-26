//! The shard hops a real stock 3.10.0 coordinator sent to the node holding
//! each primary (`fixtures/stock-3.10.0/three-nodes`): a shard bulk, a
//! refresh and a flush, each answered here as Java's primary node did.

use std::sync::Arc;

use oss_stock_wire::bulk::actions::BULK_SHARD;
use oss_stock_wire::bulk::{
    BulkShardRequest, BulkShardResponse, DocWriteRequest, ReplicationHeader, ShardInfo, Target,
};
use oss_stock_wire::shard::ShardId;
use oss_testkit::stock_fixtures::{Entry, FixtureSet, Kind};
use oss_transport::frame;
use oss_transport::stream::Input;

use super::broadcast::{FLUSH_SHARD, REFRESH_SHARD};
use super::stub::Stub;
use super::tests::{
    ILLEGAL_ARGUMENT, RETRY_ON_PRIMARY, SHARD_NOT_FOUND, call, handlers, kind, primary_stub,
};
use super::{Copy, NoShards};

pub(super) fn live() -> FixtureSet {
    FixtureSet::recorded("3.10.0", "three-nodes").unwrap()
}

/// `entry`'s message.
pub(super) fn message(set: &FixtureSet, entry: &Entry) -> Vec<u8> {
    let bytes = set.bytes(entry).unwrap();
    frame::decode(&bytes, 64 << 20).unwrap().message.to_vec()
}

/// The shard a recorded replication request names.
pub(super) fn shard_named(message: &[u8]) -> ShardId {
    let header = ReplicationHeader::read(&mut Input::new(message), false).unwrap();
    let Target::Full {
        shard: Some(shard), ..
    } = header.target
    else {
        panic!("{:?}", header.target);
    };
    shard
}

fn one_copy_answer(bytes: &[u8]) {
    let mut input = Input::new(bytes);
    let info = ShardInfo::read(&mut input).unwrap();
    input.finish("a replication response").unwrap();
    assert_eq!((info.total, info.successful), (1, 1));
    assert!(info.failures.is_empty());
}

#[test]
fn every_recorded_shard_bulk_hop_reaches_the_writer_and_answers_its_items() {
    let set = live();
    let mut seen = 0;
    for request in set.frames(BULK_SHARD, Kind::Request) {
        let bytes = message(&set, request);
        let bulk = BulkShardRequest::read(&mut Input::new(&bytes)).unwrap();
        let shard = shard_named(&bytes);
        let stub = primary_stub(&shard, "any-allocation", 1);
        let answer = call(&handlers(stub.clone()), BULK_SHARD, &bytes).expect("answered");
        let ours = BulkShardResponse::read(&mut Input::new(&answer)).unwrap();
        let java = message(&set, set.response_to(request).unwrap());
        let java = BulkShardResponse::read(&mut Input::new(&java)).unwrap();
        assert_eq!(ours.items.len(), bulk.items.len(), "{}", request.file);
        assert_eq!(ours.items.len(), java.items.len(), "{}", request.file);
        let bulks = stub.bulks();
        assert_eq!(bulks.len(), 1, "{}", request.file);
        // Every recorded item is an index or delete with its id: each
        // reaches the writer, in order, under that id.
        let asked: Vec<&str> = bulk
            .items
            .iter()
            .map(|item| match &item.as_ref().unwrap().request {
                DocWriteRequest::Index(i) => i.id.as_deref().unwrap(),
                DocWriteRequest::Delete(d) => d.id.as_str(),
                DocWriteRequest::Update(u) => panic!("{}: an update {}", request.file, u.id),
            })
            .collect();
        let written: Vec<&str> = bulks[0].operations.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(written, asked, "{}", request.file);
        let java_ids: Vec<i32> = java.items.iter().map(|i| i.id).collect();
        let our_ids: Vec<i32> = ours.items.iter().map(|i| i.id).collect();
        assert_eq!(our_ids, java_ids, "{}: item positions", request.file);
        assert_eq!((ours.shard_info.total, ours.shard_info.successful), (1, 1));
        seen += 1;
    }
    assert!(seen > 0, "no shard bulk hop in the recording");
}

#[test]
fn recorded_refreshes_and_flushes_are_answered_as_one_copy_and_only_a_refresh_asks_the_engine() {
    let set = live();
    for action in [REFRESH_SHARD, FLUSH_SHARD] {
        let mut seen = 0;
        for request in set.frames(action, Kind::Request) {
            let bytes = message(&set, request);
            // Java's own answer is a bare `ShardInfo`, the shape written here.
            let java = message(&set, set.response_to(request).unwrap());
            let mut input = Input::new(&java);
            ShardInfo::read(&mut input).unwrap();
            input.finish("a replication response").unwrap();

            let shard = shard_named(&bytes);
            let stub = primary_stub(&shard, "any-allocation", 1);
            let answer = call(&handlers(stub.clone()), action, &bytes).expect(action);
            one_copy_answer(&answer);
            let refreshed = if action == REFRESH_SHARD {
                vec![shard]
            } else {
                Vec::new()
            };
            assert_eq!(stub.refreshes(), refreshed, "{}", request.file);
            seen += 1;
        }
        assert!(seen > 0, "no {action} in the recording");
    }
}

#[test]
fn a_hop_to_a_replica_or_to_no_copy_is_refused_as_java_refuses_it() {
    // A bulk hop to either waits for the routed state: hop_tests.rs.
    let set = live();
    for action in [REFRESH_SHARD, FLUSH_SHARD] {
        let request = set.frames(action, Kind::Request).next().unwrap();
        let bytes = message(&set, request);
        let shard = shard_named(&bytes);
        let replica = Arc::new(Stub::new(
            &shard.index.name,
            &shard.index.uuid,
            shard.id,
            Copy {
                allocation_id: "r".to_owned(),
                primary: false,
                primary_term: 1,
            },
        ));
        let refused = call(&handlers(replica.clone()), action, &bytes).unwrap_err();
        assert_eq!(kind(&refused), Some(RETRY_ON_PRIMARY), "{action}");
        assert!(replica.bulks().is_empty() && replica.refreshes().is_empty());
        let refused = call(&handlers(Arc::new(NoShards)), action, &bytes).unwrap_err();
        assert_eq!(kind(&refused), Some(SHARD_NOT_FOUND), "{action}");
        let mut longer = bytes.clone();
        longer.push(0);
        let held = primary_stub(&shard, "a", 1);
        let refused = call(&handlers(held.clone()), action, &longer).unwrap_err();
        assert_eq!(
            kind(&refused),
            Some(ILLEGAL_ARGUMENT),
            "{action}: trailing bytes"
        );
        assert!(held.bulks().is_empty() && held.refreshes().is_empty());
    }
    let request = set.frames(BULK_SHARD, Kind::Request).next().unwrap();
    let mut longer = message(&set, request);
    let shard = shard_named(&longer);
    longer.push(0);
    let held = primary_stub(&shard, "a", 1);
    let refused = call(&handlers(held.clone()), BULK_SHARD, &longer).unwrap_err();
    assert_eq!(
        kind(&refused),
        Some(ILLEGAL_ARGUMENT),
        "bulk: trailing bytes"
    );
    assert!(held.bulks().is_empty());
}

/// Engines that hold one primary and implement no refresh.
struct NoRefresh(ShardId);

impl super::Shards for NoRefresh {
    fn copy(&self, shard: &ShardId) -> Option<Copy> {
        (*shard == self.0).then(|| Copy {
            allocation_id: "a".to_owned(),
            primary: true,
            primary_term: 1,
        })
    }

    fn bulk(
        &self,
        _: oss_transport::actions::write::BulkRequest<'_>,
    ) -> Result<
        oss_transport::actions::write::BulkResponse,
        oss_transport::exception::RemoteException,
    > {
        unreachable!("a refresh writes nothing")
    }

    fn get(
        &self,
        _: &oss_transport::actions::read::GetRequest,
    ) -> Result<oss_transport::actions::read::GetResponse, oss_transport::exception::RemoteException>
    {
        unreachable!("a refresh reads nothing")
    }

    fn search(
        &self,
        _: &super::SearchAsk<'_>,
    ) -> Result<Arc<dyn super::Searched>, oss_transport::exception::RemoteException> {
        unreachable!("a refresh searches nothing")
    }
}

#[test]
fn engines_without_a_refresh_refuse_it_by_name() {
    let set = live();
    let request = set.frames(REFRESH_SHARD, Kind::Request).next().unwrap();
    let bytes = message(&set, request);
    let shard = shard_named(&bytes);
    let refused = call(
        &handlers(Arc::new(NoRefresh(shard.clone()))),
        REFRESH_SHARD,
        &bytes,
    )
    .unwrap_err();
    assert_eq!(kind(&refused), Some(ILLEGAL_ARGUMENT));
    assert_eq!(
        super::tests::message(&refused),
        format!(
            "a refresh of [{}][{}] is not served on this node yet",
            shard.index.name, shard.id
        )
    );
}
