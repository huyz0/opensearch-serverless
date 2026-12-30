//! The index stats node requests a real stock 3.10.0 coordinator sent
//! (`fixtures/stock-3.10.0/three-nodes`), answered with each named copy's
//! statistics, framed as Java's own answers to the same requests.

use std::sync::Arc;

use oss_stock_cluster_state::routing::shard::ShardRouting;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, DocsStats};
use oss_testkit::stock_fixtures::Kind;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output};

use super::broadcast_tests::{live, message};
use super::stats::STATS_NODE;
use super::tests::{ILLEGAL_ARGUMENT, call, handlers, kind};
use super::{Copy, NoShards, SearchAsk, Searched, Shards};

/// Holds every copy named, and answers each with `docs` documents in the
/// sections asked.
struct HoldsAll {
    docs: i64,
    refuse: bool,
    /// The allocation id each held copy has, by shard; `None` holds every
    /// copy under the id the request names.
    held: Option<Vec<(ShardId, String)>>,
    /// The allocation ids the request names, by shard, when `held` is
    /// `None`.
    named: Vec<(ShardId, String)>,
    /// A copy whose engine answers it is not held, though the ledger lists
    /// it.
    gone: Option<ShardId>,
}

impl HoldsAll {
    fn every(copies: &[(ShardId, ShardRouting)], docs: i64, refuse: bool) -> Self {
        Self {
            docs,
            refuse,
            held: None,
            named: copies
                .iter()
                .map(|(s, r)| (s.clone(), r.allocation_id.as_ref().unwrap().id.clone()))
                .collect(),
            gone: None,
        }
    }
}

impl Shards for HoldsAll {
    fn copy(&self, shard: &ShardId) -> Option<Copy> {
        let ids = self.held.as_ref().unwrap_or(&self.named);
        ids.iter().find(|(s, _)| s == shard).map(|(_, id)| Copy {
            allocation_id: id.clone(),
            primary: true,
            primary_term: 1,
        })
    }

    fn bulk(&self, _: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        unreachable!("stats write nothing")
    }

    fn get(&self, _: &GetRequest) -> Result<GetResponse, RemoteException> {
        unreachable!("stats read no document")
    }

    fn search(&self, _: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        unreachable!("stats search nothing")
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        if self.refuse {
            return NoRefusal.stats(shard, flags);
        }
        if self.gone.as_ref() == Some(shard) {
            return Err(super::refuse::not_held(shard));
        }
        let mut stats = CommonStats::for_flags(flags);
        if let Some(docs) = stats.docs.as_mut() {
            *docs = DocsStats {
                count: self.docs,
                ..DocsStats::default()
            };
        }
        Ok(stats)
    }
}

/// Engines without statistics: the port's default.
struct NoRefusal;

impl Shards for NoRefusal {
    fn copy(&self, _: &ShardId) -> Option<Copy> {
        None
    }

    fn bulk(&self, _: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        unreachable!()
    }

    fn get(&self, _: &GetRequest) -> Result<GetResponse, RemoteException> {
        unreachable!()
    }

    fn search(&self, _: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        unreachable!()
    }
}

/// What a node request names: its flags, each copy, and the node.
fn asked(bytes: &[u8]) -> (CommonStatsFlags, Vec<(ShardId, ShardRouting)>, String) {
    let mut input = Input::new(bytes);
    oss_transport::stream::TaskId::read(&mut input).unwrap();
    oss_transport::stream::TaskId::read(&mut input).unwrap();
    input.string_array("indices").unwrap();
    for _ in 0..2 {
        let n = input.vint("set").unwrap();
        for _ in 0..n {
            input.vint("ordinal").unwrap();
        }
    }
    let flags = CommonStatsFlags::read(&mut input).unwrap();
    let count = input.vint("copies").unwrap();
    let copies = (0..count)
        .map(|_| {
            (
                ShardId::read(&mut input).unwrap(),
                ShardRouting::read(&mut input).unwrap(),
            )
        })
        .collect();
    let node = input.string("node").unwrap();
    input.finish("a node request").unwrap();
    (flags, copies, node)
}

/// The bytes a result for `shard` starts with in either answer: present,
/// then its shard id and routing.
fn result_head(shard: &ShardId, routing: &ShardRouting) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut out = Output::new(&mut bytes, 1 << 20);
    out.bool(true).unwrap();
    shard.write(&mut out).unwrap();
    routing.write(&mut out).unwrap();
    bytes
}

#[test]
fn recorded_node_requests_are_answered_framed_as_java_answered_them() {
    let set = live();
    let mut seen = 0;
    for request in set.frames(STATS_NODE, Kind::Request) {
        let bytes = message(&set, request);
        let (flags, copies, node) = asked(&bytes);
        assert!(!copies.is_empty(), "{}", request.file);
        let ours = call(
            &handlers(Arc::new(HoldsAll::every(&copies, 42, false))),
            STATS_NODE,
            &bytes,
        )
        .expect("answered");
        let java = message(&set, set.response_to(request).unwrap());

        // Both start with the node, the copies asked and as many results.
        let mut head = Vec::new();
        let mut out = Output::new(&mut head, 1 << 20);
        out.string(&node).unwrap();
        let total = i32::try_from(copies.len()).unwrap();
        out.vint(total).unwrap();
        out.vint(total).unwrap();
        assert!(java.starts_with(&head), "{}: Java's framing", request.file);
        assert!(ours.starts_with(&head), "{}", request.file);

        // Ours: each copy's result in order, its statistics those the
        // engine gave for the flags asked (commit stats absent, empty state
        // and data paths, not custom, three absent optionals), then an
        // empty exception list.
        let mut exact = head.clone();
        for (shard, routing) in &copies {
            exact.extend(result_head(shard, routing));
            let mut stats = CommonStats::for_flags(&flags);
            if let Some(docs) = stats.docs.as_mut() {
                docs.count = 42;
            }
            let mut out = Output::new(&mut exact, 1 << 20);
            stats.write(&mut out).unwrap();
            out.bool(false).unwrap();
            out.string("").unwrap();
            out.string("").unwrap();
            for _ in 0..4 {
                out.bool(false).unwrap();
            }
        }
        exact.extend([1, 0]);
        assert_eq!(ours, exact, "{}", request.file);
        // Java's first result names the same copy the same way, and its
        // statistics start with the same section present (`docs`).
        let (shard, routing) = &copies[0];
        let first = result_head(shard, routing);
        assert!(
            java[head.len()..].starts_with(&first),
            "{}: Java's first result",
            request.file
        );
        let at = head.len() + first.len();
        assert_eq!(java[at], ours[at], "{}: the docs section", request.file);
        // And ends with the same empty exception list.
        assert!(java.ends_with(&[1, 0]), "{}", request.file);
        seen += 1;
    }
    assert!(seen > 0, "no index stats node request in the recording");
}

/// The node, the copies asked and the results a node answer starts with.
fn counts(answer: &[u8]) -> (String, i32, i32) {
    let mut input = Input::new(answer);
    (
        input.string("node").unwrap(),
        input.vint("total").unwrap(),
        input.vint("results").unwrap(),
    )
}

#[test]
fn copies_not_held_here_are_left_out_as_java_leaves_out_unavailable_ones() {
    let set = live();
    let request = set
        .frames(STATS_NODE, Kind::Request)
        .find(|r| asked(&message(&set, r)).1.len() > 1)
        .expect("a node request naming several copies");
    let bytes = message(&set, request);
    let (_, copies, node) = asked(&bytes);
    let total = i32::try_from(copies.len()).unwrap();

    // Nothing held: every copy left out, the answer still whole.
    let none = call(&handlers(Arc::new(NoShards)), STATS_NODE, &bytes).expect("answered");
    assert_eq!(counts(&none), (node.clone(), total, 0));
    assert!(
        none.ends_with(&[0, 1, 0]),
        "no result, an empty exception list"
    );

    // The first copy held under another allocation id, the second under the
    // one named, the rest not at all: only the second is answered.
    let held = vec![
        (copies[0].0.clone(), "another".to_owned()),
        (
            copies[1].0.clone(),
            copies[1].1.allocation_id.as_ref().unwrap().id.clone(),
        ),
    ];
    let mut engines = HoldsAll::every(&copies, 7, false);
    engines.held = Some(held);
    let ours = call(&handlers(Arc::new(engines)), STATS_NODE, &bytes).expect("answered");
    assert_eq!(counts(&ours), (node.clone(), total, 1));
    let mut head = Vec::new();
    let mut out = Output::new(&mut head, 1 << 20);
    out.string(&node).unwrap();
    out.vint(total).unwrap();
    out.vint(1).unwrap();
    head.extend(result_head(&copies[1].0, &copies[1].1));
    assert!(ours.starts_with(&head), "the second copy's result");
}

#[test]
fn a_copy_its_engine_no_longer_holds_is_left_out_beside_one_answered() {
    let set = live();
    let request = set
        .frames(STATS_NODE, Kind::Request)
        .find(|r| asked(&message(&set, r)).1.len() > 1)
        .expect("a node request naming several copies");
    let bytes = message(&set, request);
    let (_, copies, node) = asked(&bytes);
    let total = i32::try_from(copies.len()).unwrap();
    let mut engines = HoldsAll::every(&copies, 7, false);
    engines.gone = Some(copies[0].0.clone());
    let ours = call(&handlers(Arc::new(engines)), STATS_NODE, &bytes).expect("answered");
    assert_eq!(counts(&ours), (node.clone(), total, total - 1));
    let mut head = Vec::new();
    let mut out = Output::new(&mut head, 1 << 20);
    out.string(&node).unwrap();
    out.vint(total).unwrap();
    out.vint(total - 1).unwrap();
    head.extend(result_head(&copies[1].0, &copies[1].1));
    assert!(ours.starts_with(&head), "the second copy answered first");
}

#[test]
fn engines_without_statistics_fail_the_node_request() {
    let set = live();
    let request = set.frames(STATS_NODE, Kind::Request).next().unwrap();
    let bytes = message(&set, request);
    let (_, copies, _) = asked(&bytes);
    let refused = call(
        &handlers(Arc::new(HoldsAll::every(&copies, 0, true))),
        STATS_NODE,
        &bytes,
    )
    .unwrap_err();
    assert_eq!(kind(&refused), Some(ILLEGAL_ARGUMENT));
    assert!(
        super::tests::message(&refused).contains("statistics of ["),
        "{refused:?}"
    );
    let mut longer = bytes.clone();
    longer.push(0);
    let refused = call(
        &handlers(Arc::new(HoldsAll::every(&copies, 0, false))),
        STATS_NODE,
        &longer,
    )
    .unwrap_err();
    assert_eq!(kind(&refused), Some(ILLEGAL_ARGUMENT), "trailing bytes");
}

#[test]
fn a_copy_kept_on_local_disk_names_its_data_path_as_the_node_reports_it() {
    let set = live();
    let request = set
        .frames(STATS_NODE, Kind::Request)
        .next()
        .expect("a request");
    let bytes = message(&set, request);
    let (flags, copies, _) = asked(&bytes);
    let path: super::DataPath = Arc::new(|_: &ShardId| Some("/copies/stock".to_owned()));
    let mut handlers = oss_transport::server::Handlers::new();
    handlers.insert(
        STATS_NODE.to_owned(),
        Arc::new(super::stats::Stats::new(
            Arc::new(HoldsAll::every(&copies, 42, false)),
            Some(path),
        )),
    );
    let ours = call(&handlers, STATS_NODE, &bytes).expect("answered");
    let (shard, routing) = &copies[0];
    let mut expected = result_head(shard, routing);
    let mut stats = CommonStats::for_flags(&flags);
    if let Some(docs) = stats.docs.as_mut() {
        docs.count = 42;
    }
    let mut out = Output::new(&mut expected, 1 << 20);
    stats.write(&mut out).unwrap();
    out.bool(false).unwrap();
    out.string("/copies/stock").unwrap();
    out.string("/copies/stock").unwrap();
    let found = ours
        .windows(expected.len())
        .any(|w| w == expected.as_slice());
    assert!(found, "the first copy's state and data paths");
}
