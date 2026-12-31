//! docs/specs/node-log-committer, ADR 0104 and 0106: a booted node hands its
//! write-log committer the window and the PUT-rate budget it was configured
//! with, 100 ms unless set.

use std::time::Duration;

use oss_node::boot::{NodeConfig, start};
use oss_testkit::TempDir;

fn committer_of(extra: &[(&str, &str)]) -> oss_writer::log::CommitterConfig {
    let dir = TempDir::new("boot-log-window");
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        other => extra
            .iter()
            .find(|(k, _)| *k == other)
            .map(|(_, v)| (*v).to_owned()),
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    node.log_config().expect("a writer")
}

#[test]
fn a_booted_node_writes_its_log_in_100_ms_windows() {
    let c = committer_of(&[("OSS_LOG_MAX_PUTS_PER_SECOND", "5")]);
    assert_eq!(c.window, Duration::from_millis(100));
    assert_eq!(c.put_interval, Duration::from_millis(200));
    assert_eq!(c.max_window, Duration::from_millis(250));
}

#[test]
fn a_booted_node_takes_the_window_and_the_budget_it_is_given() {
    let c = committer_of(&[
        ("OSS_LOG_WINDOW_MILLIS", "200"),
        ("OSS_LOG_MAX_PUTS_PER_SECOND", "4"),
    ]);
    assert_eq!(c.window, Duration::from_millis(200));
    assert_eq!(c.put_interval, Duration::from_millis(250));
    let off = committer_of(&[("OSS_LOG_MAX_PUTS_PER_SECOND", "0")]);
    assert_eq!(off.put_interval, Duration::ZERO);
    assert_eq!(off.window, Duration::from_millis(100));
}
