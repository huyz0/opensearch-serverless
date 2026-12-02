//! docs/specs/dynamic-commit-and-painless-limits AC-10: a settings update
//! that leaves a commit switch on without its companion is refused.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use std::sync::Arc;

use cluster_support::{call, get, rig};

// docs/specs/dynamic-commit-and-painless-limits AC-10
#[test]
fn a_commit_switch_left_on_without_its_companion_is_400_and_writes_nothing() {
    let r = rig();
    let refused = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wal.node_log.commits.staging":"false"}}"#),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused
            .text()
            .contains("[serverless.wal.node_log.commits.logged] and [serverless.wal.node_log.commits.open_from_logged] need"),
        "{}",
        refused.text()
    );
    assert_eq!(
        get(&r, "/_cluster/settings").text(),
        r#"{"persistent":{},"transient":{}}"#
    );
    // Logging off alone is taken; opening, left on, is then refused against
    // what the register holds, not only what the update names.
    let logged_and_open_off = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(
            r#"{"persistent":{"serverless.wal.node_log.commits.logged":"false","serverless.wal.node_log.commits.open_from_logged":"false"}}"#,
        ),
    );
    assert_eq!(
        logged_and_open_off.status,
        200,
        "{}",
        logged_and_open_off.text()
    );
    let open_on = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wal.node_log.commits.open_from_logged":"true"}}"#),
    );
    assert_eq!(open_on.status, 400, "{}", open_on.text());
    assert!(
        open_on
            .text()
            .contains("[serverless.wal.node_log.commits.open_from_logged] needs"),
        "{}",
        open_on.text()
    );
    // An update naming no commit switch is not refused for what is held:
    // a register a Java or older node wrote with staging off and logging on
    // still takes unrelated settings.
    oss_meta::ClusterConfig::new(Arc::clone(&r.store), "")
        .expect("the register")
        .update(
            &[
                ("serverless.wal.node_log.commits.staging", Some("false")),
                ("serverless.wal.node_log.commits.logged", Some("true")),
            ],
            &mut vec![0u8; 1 << 16],
        )
        .expect("written around the route");
    let unrelated = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.bucket":"auto"}}"#),
    );
    assert_eq!(unrelated.status, 200, "{}", unrelated.text());
    let all_off = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(
            r#"{"persistent":{"serverless.wal.node_log.commits.staging":"false","serverless.wal.node_log.commits.logged":"false"}}"#,
        ),
    );
    assert_eq!(all_off.status, 200, "{}", all_off.text());
}
