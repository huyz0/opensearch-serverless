use super::*;

use std::sync::Arc;

use oss_format::{ORIGINS_KEY, SELF_KEY, SLOTS_KEY};

use super::super::move_record::Progress;
use crate::settings::clusters_live::LiveClusters;

fn mapped(slots: &str) -> Arc<Mapped> {
    let live = LiveClusters::default();
    let held: &[(&str, &str)] = &[
        (SLOTS_KEY, slots),
        (SELF_KEY, "a"),
        (ORIGINS_KEY, "a=http://h:1,b=http://h:2"),
    ];
    live.apply(&held);
    match live.routing() {
        Some(Ok(mapped)) => mapped,
        other => panic!("the map reads: {other:?}"),
    }
}

fn entry(lo: u16, step: Step) -> Entry {
    Entry {
        lo,
        hi: lo.saturating_add(9),
        source: "a".into(),
        target: "b".into(),
        run: "r1".into(),
        step,
        start_epoch: 1,
        started_ms: 1,
        frozen_ms: Some(2),
        flip_epoch: Some(4),
        flip_ms: Some(1_000),
        ended_ms: None,
        retire: Progress::default(),
        names: super::super::move_record::Manifest::default(),
    }
}

/// Slots 0-99 given to b at epoch 4, gained at 500; the rest a's.
const MAP: &str = "4;_;0-99=b@500;100-16383=a";

#[test]
fn nothing_to_warn_of_shows_nothing() {
    let map = mapped(MAP);
    // A move in flight, and a flipped one still within its hold.
    let open = [entry(100, Step::Moving), entry(0, Step::Flipped)];
    let (body, lagging) = judge(&map, &open, 2_000, 10_000, &BTreeSet::new());
    assert_eq!(body, None);
    assert!(lagging.is_empty());
}

#[test]
fn each_kind_of_warning_is_shown() {
    let map = mapped(MAP);
    let mut left = entry(0, Step::Retired);
    left.retire.leave("tenant-1_alias");
    left.retire.left = 2;
    let mut sealed = entry(10, Step::Retiring);
    sealed.retire.walked = true;
    sealed.retire.sealed_left = 3;
    let stuck = entry(20, Step::Flipped);
    let lagging = entry(30, Step::Frozen);
    let open = [left.clone(), sealed.clone(), stuck.clone(), lagging.clone()];
    let hold = 1_000;
    let past_grace = 2_000 + STUCK_GRACE_MS;
    // The lagging move shows only at its second read in a row.
    let (body, seen) = judge(&map, &open, past_grace, hold, &BTreeSet::new());
    let body = body.unwrap();
    assert!(!body.contains(&lagging.id()), "{body}");
    assert!(seen.contains(&lagging.id()));
    let (body, _) = judge(&map, &open, past_grace, hold, &seen);
    let body = body.unwrap();
    let doc = oss_doc::mapping::json::parse(body.as_bytes()).unwrap();
    let moves = doc.get("slot_moves").unwrap();
    assert!(body.contains(&format!(
        r#""left":[{{"id":"{}","left":2,"names":["tenant-1_alias"]}}]"#,
        left.id()
    )));
    assert!(body.contains(&format!(
        r#""sealed_left":[{{"id":"{}","sealed_left":3}}]"#,
        sealed.id()
    )));
    assert!(
        body.contains(&format!(r#""stuck":["{}"]"#, stuck.id())),
        "{body}"
    );
    assert!(
        body.contains(&format!(r#""lagging":["{}"]"#, lagging.id())),
        "{body}"
    );
    assert!(moves.get("open").is_some() && moves.get("max_open").is_some());
    // Within the grace past the hold, a flipped move is not stuck.
    let (body, _) = judge(
        &map,
        std::slice::from_ref(&stuck),
        2_000 + STUCK_GRACE_MS - 1,
        hold,
        &seen,
    );
    assert_eq!(body, None);
    // Another source's entry is not this cluster's to warn of.
    let mut other = left;
    other.source = "b".into();
    assert_eq!(judge(&map, &[other], past_grace, hold, &seen).0, None);
}

#[test]
fn a_filling_register_warns() {
    let map = mapped(MAP);
    let open: Vec<Entry> = (0..NEAR_FULL)
        .map(|n| entry(u16::try_from(200 + n * 10).unwrap(), Step::Moving))
        .collect();
    let (body, _) = judge(&map, &open, 0, 0, &BTreeSet::new());
    let body = body.unwrap();
    assert!(
        body.contains(&format!(r#""open":{NEAR_FULL},"max_open":{MAX_OPEN}"#)),
        "{body}"
    );
    assert_eq!(judge(&map, &open[1..], 0, 0, &BTreeSet::new()).0, None);
}
