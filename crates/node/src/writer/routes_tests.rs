//! The defaults a route with no transport and no placement answers.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::time::Duration;

use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned, Purpose};

use super::{PrepareOutcome, RefreshFailure, Routes};

/// A route that knows one index and holds every shard itself.
struct Alone;

impl Routes for Alone {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        (name == "logs").then(|| info(name))
    }
    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }
    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        Vec::new()
    }
}

fn info(name: &str) -> IndexInfo {
    IndexInfo {
        name: name.to_owned(),
        // ALLOC: test data.
        uuid: format!("{name}-uuid"),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::of_settings(b"{}"),
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

#[test]
fn a_route_with_no_cache_resolves_by_name_and_keeps_nothing() {
    let routes = Alone;
    let found = routes.resolve("logs", Purpose::Write).expect("answers");
    assert_eq!(found.map(|i| i.uuid), Some("logs-uuid".to_owned()));
    assert!(matches!(routes.resolve("gone", Purpose::Write), Ok(None)));
    assert!(routes.cached("logs").is_none());
    assert!(matches!(
        routes.owner_without(&info("logs"), 0, "n2"),
        Owner::Local
    ));
}

#[test]
fn a_route_with_no_transport_asks_no_other_node() {
    let routes = Alone;
    let logs = info("logs");
    let held = "the shard is held by another node".to_owned();
    assert_eq!(routes.refresh_remote("n2", &logs, 0), Err(held.clone()));
    assert_eq!(
        routes.refresh_remote_outcome("n2", &logs, 0),
        Err(RefreshFailure::Unavailable(held.clone()))
    );
    assert_eq!(
        routes.count_remote("n2", &logs, 0, Duration::ZERO, true),
        Err(held.clone())
    );
    assert_eq!(
        routes
            .ids_remote("n2", &logs, 0, Some("a"), 10, Duration::ZERO)
            .map(|page| page.len()),
        Err(held.clone())
    );
    assert_eq!(routes.get_remote_as("n2", &logs, 0, "1", false), Err(held));
    assert_eq!(
        routes.nudge_remote("n2", "m1"),
        Err("no transport to tell another node".to_owned())
    );
    assert_eq!(
        routes.adopt_remote("n2", "m1"),
        Err("no transport to ask another node".to_owned())
    );
    assert_eq!(
        routes.prepare_remote("n2", ("logs", "logs-uuid"), 0, 1, 2, Vec::new()),
        PrepareOutcome::Unsupported
    );
    assert!(!routes.handed_remote("n2", ("logs", "logs-uuid"), 0, b"head", -1));
    let refused = routes
        .seal_remote("n2", &logs, 0, true, Duration::ZERO)
        .expect_err("no one to ask");
    assert_eq!(refused.reason, "no transport to ask another node to seal");
    assert!(refused.holder.is_none());
    assert_eq!(
        routes.follow_nudge_remote("n2", "f1"),
        Err("no transport to tell another node".to_owned())
    );
    assert_eq!(
        routes.leader_poll_remote("n2", &Default::default()),
        Err("no transport to ask another node".to_owned())
    );
}

#[test]
fn a_refresh_failure_carries_its_reason_whatever_its_kind() {
    assert_eq!(
        RefreshFailure::Unavailable("down".to_owned()).into_message(),
        "down"
    );
    assert_eq!(
        RefreshFailure::Failed("broke".to_owned()).into_message(),
        "broke"
    );
}
