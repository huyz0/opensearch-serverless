//! docs/specs/ebs-settings AC-11: the shards a writer's gates find short.

use super::*;
use crate::copy_gate::{MAX_SHORT, ShortNow};

fn refusing() -> Arc<Scripted> {
    Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Refused(Refusal::NoRoom))
    }))
}

// docs/specs/ebs-settings AC-11
#[test]
fn a_shard_is_short_from_a_short_round_until_a_round_with_enough() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(gates.short_now(8, 8), ShortNow::default());
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Short);
    assert_eq!(
        gates.short_now(8, 8),
        ShortNow {
            shards: 1,
            names: vec!["logs[0]".to_owned()],
            uuids: vec!["u1".to_owned()],
            capped: false,
        }
    );
    let json = gates.stats_json();
    assert!(json.contains("\"mode\":\"enforce\""), "{json}");
    assert!(json.contains("\"short\":1"), "{json}");
    assert!(
        json.contains(
            "\"short_shards\":1,\"short_shards_capped\":false,\"short_names\":[\"logs[0]\"]"
        ),
        "{json}"
    );
    // Another shard of the index, then the first one's release.
    gates
        .for_shard("logs", "u1", 3)
        .note_round(Mode::Enforce, true);
    let both = gates.short_now(1, 8);
    assert_eq!(
        (both.shards, both.names.len(), both.uuids),
        (2, 1, vec!["u1".to_owned()])
    );
    gates.forget_short("u1", 3);
    assert_eq!(gates.short_now(8, 8).shards, 1);
    // A round with enough ends it.
    gate.note_round(Mode::Enforce, false);
    assert_eq!(gates.short_now(8, 8).shards, 0);
}

// docs/specs/ebs-settings AC-11
#[test]
fn observe_shows_nothing_short_and_an_unopened_shard_is_shown_for_a_while() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Observe);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough, "observe");
    assert_eq!(gates.short_now(8, 8).shards, 0, "only enforce counts");
    gate.note_unready();
    assert_eq!(gates.short_now(8, 8).shards, 0, "observe shows nothing");
    let other = gates.for_shard("logs", "u2", 0);
    other.mark_until(Instant::now());
    let mut config = gates.config();
    config.mode = Mode::Enforce;
    gates.set_config(config);
    assert_eq!(gates.short_now(8, 8).shards, 1, "could not open");
    // An expired check is gone; a round's short outlasts a check's.
    gate.mark_until(Instant::now());
    assert_eq!(gates.short_now(8, 8).shards, 0, "expired");
    gate.note_round(Mode::Enforce, true);
    gate.mark_until(Instant::now());
    other.mark_until(Instant::now());
    assert_eq!(
        gates.short_now(8, 8).shards,
        1,
        "the round's, not the expired checks'"
    );
}

// docs/specs/ebs-settings AC-11
#[test]
fn leaving_enforce_forgets_every_short_shard() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Short);
    let mut config = gates.config();
    config.mode = Mode::Off;
    gates.set_config(config);
    assert_eq!(gates.short_now(8, 8).shards, 0, "off shows nothing");
    // Back to enforce: nothing comes back on its own.
    config.mode = Mode::Enforce;
    gates.set_config(config);
    assert_eq!(gates.short_now(8, 8).shards, 0);
    // A round under observe clears the shard too.
    gate.note_round(Mode::Enforce, true);
    gate.note_round(Mode::Observe, true);
    assert_eq!(gates.short_now(8, 8).shards, 0);
}

// docs/specs/ebs-settings AC-11
#[test]
fn the_short_set_is_bounded() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    for shard in 0..u32::try_from(MAX_SHORT + 5).expect("small") {
        gates
            .for_shard("logs", "u1", shard)
            .note_round(Mode::Enforce, true);
    }
    let full = gates.short_now(0, 0);
    assert_eq!((full.shards, full.capped), (MAX_SHORT, true));
    // Expired checks make room for a round's short.
    gates.forget_short("u1", 0);
    gates.for_shard("logs", "u1", 0).mark_until(Instant::now());
    gates.forget_short("u1", 1);
    gates.for_shard("logs", "u1", 1).mark_until(Instant::now());
    gates
        .for_shard("logs", "u2", 0)
        .note_round(Mode::Enforce, true);
    let names = gates.short_now(0, 8);
    assert_eq!(names.shards, MAX_SHORT - 1);
    assert!(names.uuids.contains(&"u2".to_owned()), "made room");
}

// docs/specs/ebs-settings AC-12
#[test]
fn the_lease_names_every_short_index_or_none() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    assert_eq!(gates.lease_short(), None);
    let uuids: Vec<String> = (0..oss_format::MAX_SHORT_UUIDS)
        .map(|i| format!("u{i}"))
        .collect();
    for uuid in &uuids {
        gates
            .for_shard("logs", uuid, 0)
            .note_round(Mode::Enforce, true);
        gates
            .for_shard("logs", uuid, 1)
            .note_round(Mode::Enforce, true);
    }
    let all = gates.lease_short().expect("short");
    assert_eq!((all.shards, all.uuids), (16, uuids));
    gates
        .for_shard("other", "v", 0)
        .note_round(Mode::Enforce, true);
    let past = gates.lease_short().expect("short");
    assert_eq!(
        (past.shards, past.uuids.len()),
        (17, 0),
        "one more than fits"
    );
    let mut config = gates.config();
    config.mode = Mode::Observe;
    gates.set_config(config);
    assert_eq!(gates.lease_short(), None, "only enforce");
}

// docs/specs/ebs-settings AC-12
#[test]
fn a_full_set_names_no_index_in_the_lease() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    for shard in 0..u32::try_from(MAX_SHORT + 1).expect("small") {
        gates
            .for_shard("logs", "u1", shard)
            .note_round(Mode::Enforce, true);
    }
    let full = gates.lease_short().expect("short");
    assert_eq!((full.shards, full.uuids.len()), (4096, 0));
}

// docs/specs/ebs-opt-in AC-6: a shard whose index enforces on its own is
// shown short whatever the cluster's mode, and a register read that keeps
// the cluster's mode does not forget it.
#[test]
fn an_index_enforcing_on_its_own_is_shown_short_under_a_cluster_observe() {
    let link = refusing();
    let (gates, _) = gates(fleet(), &link, Mode::Observe);
    gates.set_index_modes(Box::new(|_, uuid| {
        Some((uuid == "u1").then_some(Mode::Enforce))
    }));
    let own = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&own, 10, &["_0.cfs"]), GateVerdict::Short, "held back");
    let observed = gates.for_shard("logs", "u2", 0);
    assert_eq!(ask(&observed, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert_eq!(gates.short_now(8, 8).names, vec!["logs[0]".to_owned()]);
    gates.set_config(gates.config());
    assert_eq!(gates.short_now(8, 8).shards, 1, "the same mode read again");
}
