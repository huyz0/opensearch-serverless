//! What a host driving the gateway allocators relies on: failed nodes,
//! answers it gets wrong, the byte budget, and rounds that fail.

use oss_stock_allocation::{
    AllocationService, Clock, CopyRef, DelayClock, Fetch, FetchAnswer, GatewayCache, Host, Lcg,
    SequenceIds,
};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::wire::settings::{SettingValue, Settings};
use oss_stock_wire::gateway::{GatewayStartedShard, NodeGatewayStartedShardsBatch};

use crate::gateway::stored;

const CLOCK: Clock = Clock {
    nanos: 1_000_000_000_000,
    millis: 1_700_000_000_000,
};

/// A node's answer to `fetch`: the copy `held` of every shard asked, or
/// nothing.
fn answer(state: &ClusterState, fetch: &Fetch, held: Option<&str>) -> FetchAnswer {
    let node = state.nodes.nodes.get(&fetch.node).unwrap().clone();
    let shards = fetch
        .shards
        .iter()
        .map(|(s, _)| {
            let copy = held.map(|id| GatewayStartedShard {
                allocation_id: Some(id.into()),
                primary: true,
                store_exception: None,
                checkpoint: None,
            });
            (s.clone(), copy)
        })
        .collect();
    FetchAnswer::Started(NodeGatewayStartedShardsBatch { node, shards })
}

/// Rounds of one service over one cache.
struct Driver {
    service: AllocationService,
    delays: DelayClock,
    cache: GatewayCache,
}

impl Driver {
    fn new(budget: usize) -> Self {
        Self {
            service: AllocationService::new(Settings::default()),
            delays: DelayClock::new(),
            cache: GatewayCache::new(budget, Box::new(SequenceIds::new("batch-"))),
        }
    }

    fn host(&mut self) -> Host<'_> {
        Host {
            delays: &self.delays,
            clock: &CLOCK,
            ids: Box::leak(Box::new(SequenceIds::new("new-"))),
            random: Box::leak(Box::new(Lcg::new(42))),
            gateway: &mut self.cache,
            cluster_info: oss_stock_allocation::ClusterInfo::empty(),
        }
    }

    fn reroute(&mut self, state: &ClusterState) -> oss_stock_allocation::Outcome {
        let service = self.service.clone();
        service.reroute(state, &mut self.host()).unwrap()
    }
}

#[test]
fn a_terminal_failure_is_asked_again_once_every_node_is_done() {
    let state = stored();
    let mut d = Driver::new(1 << 20);
    let first = d.reroute(&state);
    let next = first.state.clone().unwrap();
    let [retry, terminal, quiet] = &first.fetches[..] else {
        panic!("three data nodes: {:?}", first.fetches);
    };
    assert!(
        d.cache
            .answer(retry, FetchAnswer::Failed { retryable: true })
    );
    assert!(
        d.cache
            .answer(terminal, FetchAnswer::Failed { retryable: false })
    );
    // The retryable node is asked again at once, in a newer round.
    let second = d.reroute(&next);
    assert_eq!(second.fetches.len(), 1);
    assert_eq!(second.fetches[0].node, retry.node);
    assert!(second.fetches[0].round > retry.round);
    // An answer for the old round is dropped, but still asks to reroute.
    assert!(d.cache.answer(retry, answer(&state, retry, None)));
    assert_eq!(d.cache.in_flight(), 2);
    assert!(
        d.cache
            .answer(&second.fetches[0], answer(&state, retry, None))
    );
    assert!(d.cache.answer(quiet, answer(&state, quiet, None)));
    // Every node is done: the failed one is dropped with a reroute asked,
    // and the round after asks it again, as Java's does.
    let third = d.reroute(&next);
    assert!(third.fetches.is_empty() && third.reroute);
    let fourth = d.reroute(&next);
    assert_eq!(fourth.fetches.len(), 1);
    assert_eq!(fourth.fetches[0].node, terminal.node);
    d.cache.clean();
    assert_eq!(d.cache.in_flight(), 0);
}

#[test]
fn answers_of_the_wrong_kind_or_node_or_batch_are_dropped() {
    let state = stored();
    let mut d = Driver::new(1 << 20);
    let first = d.reroute(&state);
    let fetch = &first.fetches[0];
    let other = &first.fetches[1];
    // Another node's answer to this fetch.
    assert!(!d.cache.answer(fetch, answer(&state, other, None)));
    let mut stranger = fetch.clone();
    stranger.batch = "no-such-batch".into();
    assert!(!d.cache.answer(&stranger, answer(&state, fetch, None)));
    let mut store = fetch.clone();
    store.kind = oss_stock_allocation::FetchKind::Store;
    assert!(!d.cache.answer(&store, answer(&state, fetch, None)));
    // The node is still asked.
    assert_eq!(d.cache.in_flight(), 3);
    assert!(format!("{:?}", d.cache).starts_with("GatewayCache"));
}

#[test]
fn an_answer_past_the_budget_leaves_its_node_out_until_cleaned() {
    let state = stored();
    let mut d = Driver::new(1);
    let first = d.reroute(&state);
    let next = first.state.clone().unwrap();
    for fetch in &first.fetches {
        let held = (fetch.node == "n2").then_some("a0");
        // Only the answer holding a copy has bytes to keep.
        assert!(d.cache.answer(fetch, answer(&state, fetch, held)));
    }
    assert_eq!(d.cache.refused_nodes(), 1);
    // Not asked again, round after round, and no reroute asked for it.
    for _ in 0..3 {
        let round = d.reroute(&next);
        assert!(round.fetches.is_empty() && !round.reroute, "{round:?}");
    }
    d.cache.clean();
    assert_eq!(d.cache.refused_nodes(), 0);
    assert_eq!(d.reroute(&next).fetches.len(), 3);
}

#[test]
fn an_answer_that_just_fits_is_kept_and_a_placed_batch_frees_its_bytes() {
    let state = stored();
    let held = |fetch: &Fetch| (fetch.node == "n2").then_some("a0");
    // The size of the one answer holding a copy, with room to spare.
    let mut roomy = Driver::new(1 << 20);
    let first = roomy.reroute(&state);
    for fetch in &first.fetches {
        assert!(
            roomy
                .cache
                .answer(fetch, answer(&state, fetch, held(fetch)))
        );
    }
    let size = roomy.cache.bytes();
    assert!(size > 0);
    assert_eq!(roomy.cache.refused_nodes(), 0);
    // A budget of exactly that size keeps it.
    let mut tight = Driver::new(size);
    let first = tight.reroute(&state);
    let next = first.state.clone().unwrap();
    for fetch in &first.fetches {
        assert!(
            tight
                .cache
                .answer(fetch, answer(&state, fetch, held(fetch)))
        );
    }
    assert_eq!(
        (tight.cache.bytes(), tight.cache.refused_nodes()),
        (size, 0)
    );
    // The same answer again would pass the budget, but the node has
    // answered already: it is not left out.
    let n2 = first.fetches.iter().find(|f| f.node == "n2").unwrap();
    assert!(tight.cache.answer(n2, answer(&state, n2, Some("a0"))));
    assert_eq!(tight.cache.refused_nodes(), 0);
    // The primary is placed, then starts: its batch, now empty, goes
    // with its bytes.
    let placed = tight.reroute(&next).state.unwrap();
    let started = CopyRef {
        shard: crate::support::shard(&placed, "i", "0"),
        allocation_id: "a0".into(),
    };
    let service = tight.service.clone();
    let after = service
        .apply_started_shards(&placed, &[started], &mut tight.host())
        .unwrap()
        .state
        .unwrap();
    tight.reroute(&after);
    assert_eq!(tight.cache.bytes(), 0);
}

#[test]
fn a_failed_round_keeps_the_fetches_already_sent() {
    let state = stored();
    let mut d = Driver::new(1 << 20);
    let first = d.reroute(&state);
    let next = first.state.clone().unwrap();
    let service = d.service.clone();
    let unknown = CopyRef {
        shard: oss_stock_allocation::ShardId::new(
            &Index {
                name: "gone".into(),
                uuid: "gone-uuid".into(),
            },
            0,
        ),
        allocation_id: "x".into(),
    };
    let failed = oss_stock_allocation::FailedShard {
        copy: unknown,
        message: "boom".into(),
        failure: None,
        mark_as_stale: false,
        node: "n1".into(),
    };
    assert!(
        service
            .apply_failed_shards(&next, &[failed], &[], &mut d.host())
            .is_err()
    );
    for fetch in &first.fetches {
        let held = (fetch.node == "n2").then_some("a0");
        assert!(d.cache.answer(fetch, answer(&state, fetch, held)));
    }
    let placed = d.reroute(&next).state.unwrap();
    let primary = placed
        .routing_table
        .indices
        .get("i")
        .unwrap()
        .shards
        .get(&0)
        .unwrap()
        .shards[..]
        .iter()
        .find(|c| c.primary)
        .unwrap()
        .clone();
    assert_eq!(primary.current_node_id.as_deref(), Some("n2"));
}

#[test]
fn a_primary_the_remote_store_would_restore_is_refused() {
    let keys = [
        "index.remote_store.enabled",
        "index.remote_store.fencing.enabled",
        "index.remote_store.auto_restore.enabled",
    ];
    // Each switch off in turn, then all on, with no copy found or a copy
    // found: only all on with no copy would restore.
    for (off, held) in [
        (Some(0), None),
        (Some(1), None),
        (Some(2), None),
        (None, None),
        (None, Some("a0")),
    ] {
        let mut state = stored();
        let meta = state.metadata.indices.make_mut("i").unwrap();
        for (k, key) in keys.iter().enumerate() {
            let on = if Some(k) == off { "false" } else { "true" };
            meta.settings
                .0
                .insert((*key).into(), SettingValue::String(on.into()));
        }
        let mut d = Driver::new(1 << 20);
        let first = d.reroute(&state);
        let next = first.state.clone().unwrap();
        for fetch in &first.fetches {
            let copy = held.filter(|_| fetch.node == "n2");
            d.cache.answer(fetch, answer(&state, fetch, copy));
        }
        let service = d.service.clone();
        let outcome = service.reroute(&next, &mut d.host());
        if off.is_none() && held.is_none() {
            let err = outcome.unwrap_err();
            assert!(
                err.to_string()
                    .contains("would restore from the remote store"),
                "{err}"
            );
        } else {
            assert!(outcome.is_ok(), "{off:?} {held:?}: {outcome:?}");
        }
    }
}

#[test]
fn a_round_that_fails_after_asking_asks_again_next_time() {
    // One shard a batch: shard 0's batch asks the nodes, then shard 2's
    // snapshot primary fails the round before the requests are handed out
    // (with the recorder's draws, shard 2's batch comes after shard 0's).
    let size = "cluster.allocator.gateway.batch_size";
    let mut one = stored();
    one.metadata
        .persistent_settings
        .0
        .insert(size.into(), SettingValue::String("1".into()));
    let bad = crate::gateway::restoring(one.clone(), 2);
    let mut d = Driver::new(1 << 20);
    for _ in 0..4 {
        let service = d.service.clone();
        assert!(service.reroute(&bad, &mut d.host()).is_err());
    }
    // Nothing was handed out: nothing is awaited, and the next good round
    // asks every node.
    assert_eq!(d.cache.in_flight(), 0);
    assert_eq!(d.reroute(&one).fetches.len(), 3);
}
