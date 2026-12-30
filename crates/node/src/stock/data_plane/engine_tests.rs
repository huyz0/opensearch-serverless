//! The engines in this module that answer for a member with no bucket yet
//! and the shard actions' view: refusals by name, and every call forwarded.

use std::sync::{Arc, Mutex};

use oss_stock_wire::stats::CommonStatsFlags;
use oss_transport::actions::read::GetRequest;
use oss_transport::actions::search_shard::Source;
use oss_transport::actions::write::BulkRequest;

use super::super::super::shard_actions::{CloseAsk, SearchAsk, Shards, refuse};
use super::super::echo::{ALL, Echo, assert_forwards, state_and_copy};
use super::super::plan::Ledger;
use super::super::support::INDEX;
use super::{Engine, Held, Later, NO_BUCKET, NoBucket, Prepared};

fn close_ask(shard: &oss_stock_wire::shard::ShardId) -> CloseAsk {
    CloseAsk {
        shard: shard.clone(),
        block_id: 4,
        block_uuid: None,
        phase1: true,
        closing: true,
        writes: true,
    }
}

#[test]
fn a_member_with_no_bucket_fails_its_copies_and_refuses_their_requests_by_name() {
    let (state, assigned) = state_and_copy();
    let shard = &assigned.shard;
    let later = Later::default();
    for engine in [&later as &dyn Engine, &NoBucket] {
        assert_eq!(engine.open(&state, &assigned).unwrap_err(), NO_BUCKET);
        assert_eq!(engine.promote(&state, &assigned).unwrap_err(), NO_BUCKET);
        assert_eq!(engine.prepare(&state, &assigned), Prepared::Ready);
        engine.close(shard);
        engine.drop_deleted(shard);
        engine.forget_deleted(&state);
        engine.tidy();
        assert!(engine.lost().is_empty());
        assert_eq!(engine.closes_at_once(), 1);
        assert_eq!(engine.opens_at_once(), 1);
        assert_eq!(engine.writes(shard), None, "no copy opens here");
        let uuid = shard.index.uuid.as_str();
        let bulk = engine.bulk(BulkRequest {
            index: INDEX.into(),
            index_uuid: Some(uuid.to_owned()),
            shard: 0,
            ..BulkRequest::default()
        });
        assert_eq!(
            bulk.unwrap_err(),
            refuse::not_held_named(INDEX, Some(uuid), 0)
        );
        let get = engine.get(&GetRequest {
            index: INDEX.into(),
            shard: 0,
            id: "1".into(),
            ..GetRequest::default()
        });
        assert_eq!(get.unwrap_err(), refuse::not_held_named(INDEX, None, 0));
        let source = Source {
            query: None,
            from: 0,
            size: 1,
            min_score: None,
            terminate_after: 0,
            timeout_millis: None,
            track_total_hits_up_to: None,
            fetch_source: None,
            aggregations: Vec::new(),
            pipelines: Vec::new(),
        };
        let searched = engine.search(&SearchAsk {
            shard,
            source: &source,
            now_millis: 0,
            sort: &[],
        });
        assert_eq!(searched.err().unwrap(), refuse::not_held(shard));
        assert_eq!(engine.refresh(shard).unwrap_err(), refuse::not_held(shard));
        let stats = engine.stats(shard, &CommonStatsFlags::default());
        assert_eq!(stats.unwrap_err(), refuse::not_held(shard));
        let close = engine.verify_close(&close_ask(shard)).unwrap_err();
        assert!(
            close
                .message
                .as_deref()
                .is_some_and(|m| m.contains("a close of [logs][0] is not served")),
            "{close:?}"
        );
    }
}

#[test]
fn a_member_s_engine_once_set_takes_every_call_and_is_set_once() {
    let later = Later::default();
    let echo = Arc::new(Echo::default());
    assert!(later.set(Arc::clone(&echo) as Arc<dyn Engine>));
    assert!(
        !later.set(Arc::new(NoBucket)),
        "a second engine changes nothing"
    );
    let (state, assigned) = state_and_copy();
    assert_forwards(&later, &echo, (&state, &assigned), &ALL);
}

#[test]
fn the_shard_actions_reach_the_engine_and_the_ledger_names_no_copy_it_does_not_hold() {
    let echo = Arc::new(Echo::default());
    let held = Held {
        ledger: Arc::new(Mutex::new(Ledger::default())),
        engine: Arc::clone(&echo) as Arc<dyn Engine>,
    };
    let (_, assigned) = state_and_copy();
    let shard = &assigned.shard;
    assert!(held.copy(shard).is_none());
    let message = |e: oss_transport::exception::RemoteException| e.message.unwrap_or_default();
    let bulk = held.bulk(BulkRequest {
        index: INDEX.into(),
        shard: 0,
        ..BulkRequest::default()
    });
    assert_eq!(message(bulk.unwrap_err()), "echo bulk");
    let get = held.get(&GetRequest::default());
    assert_eq!(message(get.unwrap_err()), "echo get");
    let source = Source {
        query: None,
        from: 0,
        size: 1,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    };
    let searched = held.search(&SearchAsk {
        shard,
        source: &source,
        now_millis: 0,
        sort: &[],
    });
    assert_eq!(message(searched.err().unwrap()), "echo search");
    assert_eq!(message(held.refresh(shard).unwrap_err()), "echo refresh");
    let close = held.verify_close(&close_ask(shard));
    assert_eq!(message(close.unwrap_err()), "echo verify_close");
    let stats = held.stats(shard, &CommonStatsFlags::default());
    assert_eq!(message(stats.unwrap_err()), "echo stats");
    assert_eq!(
        echo.take(),
        ["bulk", "get", "search", "refresh", "verify_close", "stats"]
    );
}
