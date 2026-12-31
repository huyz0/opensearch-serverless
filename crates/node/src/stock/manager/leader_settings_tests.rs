use oss_stock_cluster_state::wire::settings::SettingValue;
use oss_stock_coordination::CheckSettings;

use super::*;

fn state() -> ClusterState {
    super::super::allocation::tests::recorded("new_index_r0")
}

fn set(settings: &mut Settings, key: &str, value: &str) {
    settings
        .0
        .insert(key.into(), SettingValue::String(value.into()));
}

#[test]
fn unset_keys_read_as_javas_defaults() {
    let last = LeaderSettings {
        publish_timeout_ms: 5,
        auto_shrink: false,
        lag_timeout_ms: 6,
        shard_state_reroute_priority: Priority::Urgent,
        follower_check: CheckSettings {
            interval: 7,
            timeout: 8,
            retry_count: 9,
        },
    };
    // A key removed goes back to its default, not to the last value.
    assert_eq!(
        read(&Settings::default(), &state(), &last),
        LeaderSettings::default()
    );
}

#[test]
fn transient_over_persistent_over_the_node() {
    let mut node = Settings::default();
    set(&mut node, PUBLISH_TIMEOUT, "1s");
    set(&mut node, LAG_TIMEOUT, "2s");
    set(&mut node, AUTO_SHRINK, "false");
    let mut state = state();
    set(
        &mut state.metadata.persistent_settings,
        PUBLISH_TIMEOUT,
        "3s",
    );
    set(
        &mut state.metadata.persistent_settings,
        REROUTE_PRIORITY,
        "high",
    );
    set(
        &mut state.metadata.transient_settings,
        PUBLISH_TIMEOUT,
        "4s",
    );
    set(
        &mut state.metadata.transient_settings,
        FOLLOWER_CHECK[0],
        "500ms",
    );
    set(
        &mut state.metadata.transient_settings,
        FOLLOWER_CHECK[1],
        "20s",
    );
    set(&mut state.metadata.transient_settings, FOLLOWER_RETRY, "5");
    let read = read(&node, &state, &LeaderSettings::default());
    assert_eq!(read.publish_timeout_ms, 4_000);
    assert_eq!(read.lag_timeout_ms, 2_000);
    assert!(!read.auto_shrink);
    assert_eq!(read.shard_state_reroute_priority, Priority::High);
    assert_eq!(
        read.follower_check,
        CheckSettings {
            interval: 500,
            timeout: 20_000,
            retry_count: 3,
        },
        "the retry count is the node's only"
    );
    set(&mut node, FOLLOWER_RETRY, "5");
    let read = super::read(&node, &state, &LeaderSettings::default());
    assert_eq!(read.follower_check.retry_count, 5);
}

#[test]
fn a_value_java_refuses_keeps_the_last_good_one() {
    let last = LeaderSettings {
        publish_timeout_ms: 1_234,
        lag_timeout_ms: 2_345,
        auto_shrink: false,
        shard_state_reroute_priority: Priority::Urgent,
        follower_check: CheckSettings {
            interval: 300,
            timeout: 400,
            retry_count: 7,
        },
    };
    let mut state = state();
    let persistent = &mut state.metadata.persistent_settings;
    set(persistent, PUBLISH_TIMEOUT, "0");
    set(persistent, LAG_TIMEOUT, "soon");
    set(persistent, AUTO_SHRINK, "yes");
    set(persistent, REROUTE_PRIORITY, "languid");
    set(persistent, FOLLOWER_CHECK[0], "1ms");
    set(persistent, FOLLOWER_CHECK[1], "151s");
    let mut node = Settings::default();
    set(&mut node, FOLLOWER_RETRY, "0");
    assert_eq!(read(&node, &state, &last), last);
}

#[test]
fn timeouts_have_no_maximum_and_priorities_ignore_case() {
    let mut state = state();
    let persistent = &mut state.metadata.persistent_settings;
    set(persistent, PUBLISH_TIMEOUT, "1h");
    set(persistent, LAG_TIMEOUT, "1ms");
    set(persistent, REROUTE_PRIORITY, "Urgent");
    let read = read(&Settings::default(), &state, &LeaderSettings::default());
    assert_eq!(read.publish_timeout_ms, 3_600_000);
    assert_eq!(read.lag_timeout_ms, 1);
    assert_eq!(read.shard_state_reroute_priority, Priority::Urgent);
    assert_eq!(super::priority("NORMAL"), Ok(Priority::Normal));
    assert_eq!(super::boolean("true"), Ok(true));
    assert_eq!(super::time("1d"), Ok(86_400_000));
    assert_eq!(super::time("0ms"), Err("below the setting's minimum"));
}
