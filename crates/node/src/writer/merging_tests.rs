use oss_mem::BudgetConfig;

use super::*;

fn budget(open_indexes: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(open_indexes.saturating_mul(2))
            .with_pool(Pool::OpenIndexes, open_indexes)
            .expect("fits"),
    )
}

fn get<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| (*v).to_owned())
    }
}

// docs/specs/writer-segment-merge AC-4
#[test]
fn one_merge_runs_at_a_time_and_the_next_is_refused_not_waited_for() {
    let gate = NodeMergeGate::in_pool(budget(1 << 20), Pool::OpenIndexes);
    let first = gate.try_start(1024).expect("granted");
    assert!(gate.try_start(1024).is_none(), "a second is refused");
    assert_eq!(gate.skipped(), (1, 0));
    drop(first);
    assert!(gate.try_start(1024).is_some(), "the permit came back");
}

// docs/specs/writer-segment-merge AC-4
#[test]
fn a_merge_the_pool_cannot_hold_is_refused_and_gives_the_permit_back() {
    let gate = NodeMergeGate::in_pool(budget(1024), Pool::OpenIndexes);
    assert!(gate.try_start(1 << 20).is_none());
    assert_eq!(gate.skipped(), (0, 1));
    assert!(gate.try_start(512).is_some(), "the permit was not kept");
}

// ADR 0219: a member's merges run inside bytes held for them.
#[test]
fn a_gate_holding_its_bytes_merges_however_full_the_pool_is() {
    let budget = budget(4096);
    let mut standing = budget.empty(Pool::OpenIndexes);
    standing.charge_past_limit(1024);
    let gate = NodeMergeGate::holding(budget.clone(), standing);
    let mut shards = budget.empty(Pool::OpenIndexes);
    shards.charge_past_limit(8192);
    let merging = gate.try_start(1024).expect("held already");
    assert_eq!(
        budget.in_use(Pool::OpenIndexes),
        1024 + 8192,
        "nothing more taken"
    );
    drop(merging);
    assert!(gate.try_start(1025).is_none(), "the rest from a full pool");
    assert_eq!(gate.skipped(), (0, 1));
    assert_eq!(budget.in_use(Pool::OpenIndexes), 1024 + 8192);
    drop(shards);
    let larger = gate.try_start(1024 + 100).expect("the rest fits the pool");
    assert_eq!(budget.in_use(Pool::OpenIndexes), 1024 + 100);
    drop(larger);
    assert_eq!(budget.in_use(Pool::OpenIndexes), 1024);
}

// docs/specs/writer-segment-merge AC-4
#[test]
fn the_reservation_is_given_back_when_the_guard_drops() {
    let budget = budget(4096);
    let gate = NodeMergeGate::in_pool(budget.clone(), Pool::OpenIndexes);
    let held = gate.try_start(4096).expect("granted");
    assert_eq!(budget.in_use(Pool::OpenIndexes), 4096);
    drop(held);
    assert_eq!(budget.in_use(Pool::OpenIndexes), 0);
}

// docs/specs/writer-segment-merge AC-5, AC-12
#[test]
fn merging_is_on_by_default_off_by_its_variable_and_each_bound_is_read_and_checked() {
    let on = MergeConfig::read(&get(&[])).expect("defaults");
    assert!(on.enabled);
    assert_eq!(
        MergeConfig {
            enabled: false,
            ..on
        },
        MergeConfig::off()
    );
    let off = MergeConfig::read(&get(&[("OSS_WRITER_MERGE", "false")])).expect("read");
    assert_eq!(off, MergeConfig::off());
    let on = MergeConfig::read(&get(&[
        ("OSS_WRITER_MERGE", "true"),
        ("OSS_WRITER_MERGE_SEGMENTS_PER_TIER", "4"),
        ("OSS_WRITER_MERGE_AT_ONCE", "6"),
        ("OSS_WRITER_MERGE_MAX_SEGMENT_MB", "16"),
    ]))
    .expect("read");
    assert_eq!(
        (on.enabled, on.segments_per_tier, on.max_merge_at_once),
        (true, 4, 6)
    );
    assert_eq!(on.max_merged_segment_bytes, 16 << 20);
    for (key, value) in [
        ("OSS_WRITER_MERGE", "yes"),
        ("OSS_WRITER_MERGE_SEGMENTS_PER_TIER", "1"),
        ("OSS_WRITER_MERGE_AT_ONCE", "65"),
        ("OSS_WRITER_MERGE_MAX_SEGMENT_MB", "0"),
        ("OSS_WRITER_MERGE_MAX_SEGMENT_MB", "many"),
    ] {
        assert!(MergeConfig::read(&get(&[(key, value)])).is_err(), "{key}");
    }
}

// docs/specs/index-merge-policy AC-1
#[test]
fn an_indexs_policy_takes_the_nodes_place_within_the_node_settings_bounds() {
    let node = MergeSettings {
        segments_per_tier: 8,
        max_merge_at_once: 10,
        max_merged_segment_bytes: 64 << 20,
    };
    let same = resolved(&node, IndexMergePolicy::default());
    assert_eq!(
        (
            same.segments_per_tier,
            same.max_merge_at_once,
            same.max_merged_segment_bytes
        ),
        (8, 10, 64 << 20)
    );
    let own = resolved(
        &node,
        IndexMergePolicy {
            segments_per_tier: Some(16),
            max_merge_at_once: Some(12),
            max_merged_segment_bytes: Some(16 << 20),
        },
    );
    assert_eq!(
        (
            own.segments_per_tier,
            own.max_merge_at_once,
            own.max_merged_segment_bytes
        ),
        (16, 12, 16 << 20)
    );
    // An index lowers the node's merged-segment cap, never raises it.
    let above = IndexMergePolicy {
        max_merged_segment_bytes: Some(256 << 20),
        ..IndexMergePolicy::default()
    };
    assert_eq!(resolved(&node, above).max_merged_segment_bytes, 64 << 20);
    // Stock takes a 5gb cap and 100 tiers; the node merges at its
    // settings' bounds and its own merged-segment cap.
    let past = resolved(
        &node,
        IndexMergePolicy {
            segments_per_tier: Some(100),
            max_merge_at_once: Some(1000),
            max_merged_segment_bytes: Some(5 << 30),
        },
    );
    assert_eq!(
        (
            past.segments_per_tier,
            past.max_merge_at_once,
            past.max_merged_segment_bytes
        ),
        (64, 64, 64 << 20)
    );
    let zero = IndexMergePolicy {
        max_merged_segment_bytes: Some(0),
        ..IndexMergePolicy::default()
    };
    assert_eq!(resolved(&node, zero).max_merged_segment_bytes, 1 << 20);
}
