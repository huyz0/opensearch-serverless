//! Tests of the create check against the slot map a node follows.

use super::*;
use crate::settings::clusters_fence::FrozenCheck;
use oss_meta::MetaError;
fn source<'a>(pairs: &'a [(&'a str, &'a str)]) -> &'a [(&'a str, &'a str)] {
    pairs
}

fn status(result: Result<(), MetaError>) -> Option<u16> {
    match result {
        Ok(()) => None,
        Err(MetaError::Refused { status, .. }) => Some(status),
        Err(other) => panic!("{other}"),
    }
}

// acme -> 7695, globex -> 12846, initech -> 11329, tenant-42 -> 3554.
const ORIGINS: &str = "a=http://10.0.0.1:9200,b=http://10.0.0.2:9200,c=http://10.0.0.3:9200";
const MAP: &str = "3;_;0-5000=a;5001-8000=a>b;8001-12000=b@1000000;12001-16383=c";

#[test]
fn without_a_map_every_name_is_created() {
    let live = LiveClusters::default();
    live.answered();
    assert_eq!(status(live.may_create("acme_x", 0)), None);
    live.apply(&source(&[(SELF_KEY, "a")]));
    assert_eq!(status(live.may_create("acme_x", 0)), None);
}

#[test]
fn nothing_is_created_before_the_register_answers() {
    let live = LiveClusters::default();
    assert_eq!(status(live.may_create("acme_x", 0)), Some(503));
    // The cluster's own names are not placed, so they wait for nothing.
    assert_eq!(status(live.may_create(".plugins-ml-config", 0)), None);
    // A register never written answers with no newer value: still read.
    live.answered();
    assert_eq!(status(live.may_create("acme_x", 0)), None);
    // A register that answered with values marks it answered too.
    let applied = LiveClusters::default();
    applied.apply(&source(&[(SELF_KEY, "a")]));
    assert_eq!(status(applied.may_create("acme_x", 0)), None);
}

#[test]
fn a_name_is_created_only_in_a_slot_this_cluster_may_create_in() {
    let live = LiveClusters::default();
    live.apply(&source(&[
        (SLOTS_KEY, MAP),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "b"),
    ]));
    // Another cluster's slot: refused for good.
    assert_eq!(status(live.may_create("tenant-42_x", 2_000_000)), Some(400));
    // A moving slot, on either side: refused until the move ends.
    assert_eq!(status(live.may_create("acme_x", 2_000_000)), Some(503));
    // A gained slot, within the pause and its skew margin, then after.
    let pause = pause_ms(GAIN_PAUSE.default());
    let until = 1_000_000 + pause + SKEW_MS;
    assert_eq!(status(live.may_create("initech_x", until - 1)), Some(503));
    assert_eq!(status(live.may_create("initech_x", until)), None);
    // A data stream's backing index follows its stream; system names stay.
    assert_eq!(
        status(live.may_create(".ds-tenant-42_s-000001", until)),
        Some(400)
    );
    for name in [
        ".plugins-ml-config",
        ".opendistro-job",
        ".opensearch-x",
        ".tasks",
        ".ql-x",
    ] {
        assert_eq!(status(live.may_create(name, until)), None, "{name}");
    }
    // A user's dot name is placed like any other: `.kibana` is slot 15429, c's.
    assert_eq!(oss_format::slot_of(".kibana"), 15_429);
    assert_eq!(status(live.may_create(".kibana_1", until)), Some(400));
}

#[test]
fn the_pause_follows_its_setting() {
    let live = LiveClusters::default();
    live.apply(&source(&[
        (SLOTS_KEY, MAP),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "b"),
        (GAIN_PAUSE.key(), "3600"),
    ]));
    let until = 1_000_000 + 3_600_000 + SKEW_MS;
    assert_eq!(status(live.may_create("initech_x", until - 1)), Some(503));
    assert_eq!(status(live.may_create("initech_x", until)), None);
}

#[test]
fn a_map_that_does_not_read_refuses_every_create_for_now() {
    let live = LiveClusters::default();
    live.apply(&source(&[(SLOTS_KEY, "garbage"), (SELF_KEY, "a")]));
    assert_eq!(status(live.may_create("tenant-42_x", 0)), Some(503));
    live.apply(&source(&[(SLOTS_KEY, MAP)]));
    assert_eq!(status(live.may_create("tenant-42_x", 0)), Some(503));
    // Mended, it is followed again; a cleared map is one cluster.
    live.apply(&source(&[
        (SLOTS_KEY, MAP),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "a"),
    ]));
    assert_eq!(status(live.may_create("tenant-42_x", 0)), None);
    live.apply(&source(&[]));
    assert_eq!(status(live.may_create("globex_x", 0)), None);
}

#[test]
fn the_catalog_check_asks_the_live_map() {
    let live = Arc::new(LiveClusters::default());
    live.apply(&source(&[
        (SLOTS_KEY, MAP),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "c"),
    ]));
    let check = SlotCheck::new(Arc::clone(&live));
    assert_eq!(status(check.check("globex_x")), None);
    assert_eq!(status(check.check("tenant-42_x")), Some(400));
}

#[test]
fn only_this_clusters_frozen_slots_are_frozen_here() {
    let live = LiveClusters::default();
    assert!(!live.frozen_here("acme_x"));
    let frozen = "4;_;0-5000=a>b!;5001-8000=a>b;8001-12000=b>a!;12001-16383=c";
    live.apply(&source(&[
        (SLOTS_KEY, frozen),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "a"),
    ]));
    assert!(live.frozen_here("tenant-42_x"));
    // A data stream's backing index goes with its stream's slot.
    assert!(live.frozen_here(".ds-tenant-42_logs-000001"));
    // Moving, not frozen, takes writes.
    assert!(!live.frozen_here("acme_x"));
    // Another cluster's slot, frozen or not, takes none here.
    assert!(live.frozen_here("initech_x"));
    assert!(live.frozen_here("globex_x"));
    live.apply(&source(&[(SLOTS_KEY, "5;_;0-16383=a"), (SELF_KEY, "a")]));
    assert!(!live.frozen_here("tenant-42_x"));
    // This cluster's own names are never frozen.
    assert!(!live.frozen_here(".plugins-ml-config"));
    live.apply(&source(&[(SLOTS_KEY, "garbage"), (SELF_KEY, "a")]));
    assert!(!live.frozen_here("tenant-42_x"));
}

// AC-47
#[test]
fn a_node_whose_map_read_is_too_old_creates_and_deletes_nothing() {
    let live = Arc::new(LiveClusters::default());
    let key = MAP_MAX_AGE.key();
    live.apply(&source(&[
        (SLOTS_KEY, MAP),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "a"),
        (key, "5"),
    ]));
    live.answered();
    let creates = SlotCheck::new(Arc::clone(&live));
    let changes = FrozenCheck::new(Arc::clone(&live));
    assert_eq!(status(creates.check("tenant-42_x")), None);
    assert_eq!(status(changes.check_delete("tenant-42_x")), None);
    live.map_age().age_by(6_000);
    assert_eq!(status(creates.check("tenant-42_x")), Some(503));
    assert_eq!(status(changes.check_delete("tenant-42_x")), Some(503));
    assert_eq!(status(changes.check("tenant-42_x")), Some(503));
    // The cluster's own names are never placed, so never fenced.
    assert_eq!(status(creates.check(".plugins-ml-config")), None);
    // A read, newer or not, lifts it.
    live.answered();
    assert_eq!(status(creates.check("tenant-42_x")), None);
    // Without a map one cluster moves nothing: no fence.
    let alone = Arc::new(LiveClusters::default());
    alone.apply(&source(&[(key, "5")]));
    alone.answered();
    alone.map_age().age_by(6_000);
    let creates = SlotCheck::new(Arc::clone(&alone));
    assert_eq!(status(creates.check("tenant-42_x")), None);
    assert_eq!(
        status(FrozenCheck::new(alone).check_delete("tenant-42_x")),
        None
    );
    // One of several clusters with no map read yet is fenced: a map may
    // have been set since.
    let named = Arc::new(LiveClusters::default());
    named.apply(&source(&[(SELF_KEY, "a"), (key, "5")]));
    named.answered();
    named.map_age().age_by(6_000);
    assert_eq!(
        status(SlotCheck::new(named).check("tenant-42_x")),
        Some(503)
    );
}
