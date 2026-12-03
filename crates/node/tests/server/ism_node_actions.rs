//! docs/specs/ism AC-6 and AC-15: the runner's rollover and snapshot reach the
//! routes of a started node, through the in-process call.

use std::net::TcpListener;

use oss_node::assemble::Config;
use oss_node::ism_run::backend::Backend;

use crate::assemble::{assembled_with, call, config};
use crate::support;

const KEY: &str = "index.plugins.index_state_management.rollover_alias";

#[test]
fn a_rollover_action_rolls_the_alias_of_the_index_setting_through_the_node() {
    let (node, _store, budget) = assembled_with(&config(), 256 << 20);
    let backend = node.ism_backend();
    // before the server is up the routes are not reachable
    assert!(
        backend
            .rollover("logs-000001")
            .unwrap_err()
            .contains("not up")
    );
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    let made = call(
        &running,
        "PUT",
        "/logs-000001",
        Some(&format!(r#"{{"settings":{{"{KEY}":"logs"}}}}"#)),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let aliased = call(
        &running,
        "POST",
        "/_aliases",
        Some(
            r#"{"actions":[{"add":{"index":"logs-000001","alias":"logs","is_write_index":true}}]}"#,
        ),
    );
    assert_eq!(aliased.status, 200, "{}", aliased.text());

    backend.rollover("logs-000001").expect("rolls over");
    let aliases = call(&running, "GET", "/_alias/logs", None);
    assert_eq!(aliases.status, 200, "{}", aliases.text());
    assert!(aliases.text().contains("logs-000002"), "{}", aliases.text());

    // an index with no rollover alias is a failed step naming the setting
    call(&running, "PUT", "/plain", None);
    let none = backend.rollover("plain").unwrap_err();
    assert!(none.contains("rollover_alias"), "{none}");
}

#[test]
fn a_rollover_run_again_after_the_alias_moved_is_a_success_that_rolls_nothing() {
    let (node, _store, budget) = assembled_with(&config(), 256 << 20);
    let backend = node.ism_backend();
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    let made = call(
        &running,
        "PUT",
        "/logs-000001",
        Some(&format!(r#"{{"settings":{{"{KEY}":"logs"}}}}"#)),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    call(
        &running,
        "POST",
        "/_aliases",
        Some(
            r#"{"actions":[{"add":{"index":"logs-000001","alias":"logs","is_write_index":true}}]}"#,
        ),
    );
    backend.rollover("logs-000001").expect("rolls over");
    // a step re-run after an abandoned claim asks again for the old index
    backend
        .rollover("logs-000001")
        .expect("the alias already moved: a success");
    let third = call(&running, "GET", "/logs-000003", None);
    assert_eq!(third.status, 404, "a second roll made {}", third.text());
    let aliases = call(&running, "GET", "/_alias/logs", None).text();
    assert!(aliases.contains("logs-000002"), "{aliases}");
}

#[test]
fn a_snapshot_action_reaches_the_take_route_and_returns_its_refusal() {
    let on = Config {
        snapshots: true,
        snapshots_take: true,
        ..config()
    };
    let (node, _store, budget) = assembled_with(&on, 256 << 20);
    let backend = node.ism_backend();
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    let repo = call(
        &running,
        "PUT",
        "/_snapshot/backups",
        Some(r#"{"type":"fs","settings":{"location":"x","remote_store_index_shallow_copy":true}}"#),
    );
    assert_eq!(repo.status, 200, "{}", repo.text());
    assert_eq!(call(&running, "PUT", "/logs", None).status, 200);
    // the take route is reached with the repository and name, and its own
    // refusal comes back as the step's failure: no shard of the new index has
    // published a commit to capture
    let refused = backend.snapshot("logs", "backups", "daily-1").unwrap_err();
    assert!(refused.contains("/_snapshot/backups/daily-1"), "{refused}");
    assert!(refused.contains("published nothing"), "{refused}");
    // a repository that was never registered is a failure naming it
    let missing = backend.snapshot("logs", "nope", "daily-1").unwrap_err();
    assert!(missing.contains("nope"), "{missing}");
}

#[test]
fn a_snapshot_action_completes_once_the_shard_has_published_a_commit() {
    use oss_blob::BlobStore;
    use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest};
    let on = Config {
        snapshots: true,
        snapshots_take: true,
        ..config()
    };
    let (node, store, budget) = assembled_with(&on, 256 << 20);
    let backend = node.ism_backend();
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    let repo = call(
        &running,
        "PUT",
        "/_snapshot/backups",
        Some(r#"{"type":"fs","settings":{"location":"x","remote_store_index_shallow_copy":true}}"#),
    );
    assert_eq!(repo.status, 200, "{}", repo.text());
    assert_eq!(
        call(
            &running,
            "PUT",
            "/logs",
            Some(r#"{"settings":{"index.number_of_shards":1}}"#)
        )
        .status,
        200
    );
    let settings = call(&running, "GET", "/logs/_settings", None);
    let uuid = serde_json::from_str::<serde_json::Value>(&settings.text()).expect("json")["logs"]
        ["settings"]["index"]["uuid"]
        .as_str()
        .expect("the index uuid")
        .to_owned();
    // the shard's register holds a commit, as a refresh that published leaves it
    let at = ShardRef {
        index: "logs",
        uuid: &uuid,
        shard: 0,
    };
    let entries = [ManifestEntry {
        name: "_0.si",
        location: FileLocation::Whole { term_dir: "t=1" }.encode(),
        length: 7,
    }];
    let value = encode_manifest(1, Some("n1"), &entries, -1, -1).expect("encodes");
    store
        .create_register(&at.manifest_key("").expect("key"), &value)
        .expect("publishes");
    backend
        .snapshot("logs", "backups", "daily-1")
        .expect("the step succeeds");
    let read = call(&running, "GET", "/_snapshot/backups/daily-1", None);
    assert_eq!(read.status, 200, "{}", read.text());
    assert!(read.text().contains("daily-1"), "{}", read.text());
    // taken again under the same name is a success, not a failed step
    backend
        .snapshot("logs", "backups", "daily-1")
        .expect("a repeat is a success");
}

#[test]
fn with_ism_off_its_paths_answer_no_handler_found() {
    let off = config();
    oss_node::plugin_gates::PluginGates::set(&off.live.ism, false);
    let (node, _store, budget) = assembled_with(&off, 256 << 20);
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    for path in ["/_plugins/_ism/policies", "/_opendistro/_ism/policies"] {
        let r = call(&running, "GET", path, None);
        assert_eq!(r.status, 400, "{path}: {}", r.text());
        assert!(r.text().contains("no handler found"), "{}", r.text());
    }
}

const INTERVAL: &str = "plugins.index_state_management.job_interval";

#[test]
fn the_job_interval_is_checked_stored_and_removed_as_the_plugin_does() {
    let (node, _store, budget) = assembled_with(&config(), 256 << 20);
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    let put = |value: &str| {
        call(
            &running,
            "PUT",
            "/_cluster/settings",
            Some(&format!(r#"{{"persistent":{{"{INTERVAL}":{value}}}}}"#)),
        )
    };
    let set = put("1");
    assert_eq!(set.status, 200, "{}", set.text());
    let read = call(
        &running,
        "GET",
        "/_cluster/settings?flat_settings=true",
        None,
    );
    assert!(
        read.text().contains(&format!(r#""{INTERVAL}":"1""#)),
        "{}",
        read.text()
    );
    for bad in ["0", "-2", r#""soon""#] {
        let r = put(bad);
        assert_eq!(r.status, 400, "{bad}: {}", r.text());
        assert!(r.text().contains("job_interval"), "{}", r.text());
    }
    // a refused value changed nothing
    let read = call(
        &running,
        "GET",
        "/_cluster/settings?flat_settings=true",
        None,
    );
    assert!(read.text().contains(&format!(r#""{INTERVAL}":"1""#)));
    let gone = put("null");
    assert_eq!(gone.status, 200, "{}", gone.text());
    let read = call(
        &running,
        "GET",
        "/_cluster/settings?flat_settings=true",
        None,
    );
    assert!(!read.text().contains("job_interval"), "{}", read.text());
}
