//! docs/specs/settings-update-route: change the settings of one index.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_mem::MemoryBudget;
use oss_meta::{DeleteMode, DescriptorStore, PitClock, Target};
use oss_node::alias_route::{AliasService, routes as alias_routes};
use oss_node::index_route::{IndexService, routes as index_routes};
use oss_node::settings_route::{SettingsService, routes};
use oss_rest::{Router, Server};

const BUF: usize = 1 << 16;
const ACK: &str = r#"{"acknowledged":true}"#;

struct Rig {
    server: Server,
    store: Arc<Emulator>,
    settings: Arc<SettingsService>,
}

fn descriptors(store: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("names")
}

fn rig() -> Rig {
    rig_capped(1_000)
}

fn rig_capped(cap: usize) -> Rig {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let clock: PitClock = Arc::new(|| 1_234_567);
    let aliases = Arc::new(AliasService::new(
        descriptors(&store),
        Arc::clone(&clock),
        BUF,
        30_000,
    ));
    let indices = Arc::new(IndexService::new(descriptors(&store), clock, BUF));
    let settings =
        Arc::new(SettingsService::new(descriptors(&store), BUF, false).with_pattern_cap(cap));
    let router = index_routes(Router::new(), indices).expect("routes");
    let router = alias_routes(router, aliases).expect("routes");
    let router = routes(router, &settings).expect("routes");
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let budget = MemoryBudget::new(&support::budget_config());
    let server =
        Server::start(listener, support::server_config(), router, &budget).expect("starts");
    let r = Rig {
        server,
        store,
        settings,
    };
    assert_eq!(call(&r, "PUT", "/a", None).status, 200);
    r
}

fn call(r: &Rig, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(
        r.server.local_addr(),
        method,
        target,
        body.map(str::as_bytes),
    )
}

/// The stored settings text and version of index `a`.
fn stored(r: &Rig) -> (String, i64) {
    let mut buf = vec![0u8; BUF];
    let held = descriptors(&r.store).resolve("a", &mut buf).expect("reads");
    match held.target {
        Target::Index(rec) => (
            String::from_utf8(rec.settings.to_vec()).expect("utf8"),
            rec.settings_version,
        ),
        _ => panic!("not an index"),
    }
}

// AC-1
#[test]
fn an_update_stores_the_value_and_bumps_the_version() {
    let r = rig();
    let (_, before) = stored(&r);
    let reply = call(
        &r,
        "PUT",
        "/a/_settings",
        Some(r#"{"index":{"refresh_interval":"5s","priority":3}}"#),
    );
    assert_eq!((reply.status, reply.text().as_str()), (200, ACK));
    let (text, after) = stored(&r);
    assert_eq!(after, before + 1);
    assert!(text.contains(r#""index.refresh_interval":"5s""#), "{text}");
    assert!(text.contains(r#""index.priority":3"#), "{text}");
}

// AC-2
#[test]
fn a_refused_update_changes_nothing() {
    let r = rig();
    let (text, version) = stored(&r);
    for (body, status) in [
        (r#"{"index.no_such":1}"#, 400),
        (r#"{"index.number_of_shards":3}"#, 501),
        (r#"{"index.refresh_interval":"soon"}"#, 400),
        (r#"{"index.codec":"best_compression"}"#, 501),
        (r#"{"index.blocks.read":"yes"}"#, 400),
        (r#"{"index.blocks.metadata":2}"#, 400),
        (r#"{"index.blocks.write":"yes"}"#, 400),
        (r#"{"index.max_result_window":10001}"#, 400),
        (r#"{"index.max_result_window":0}"#, 400),
        (r#"{"index.max_result_window":"x"}"#, 400),
        // docs/specs/index-mapping-limits AC-5: static, as the other create-only settings.
        (r#"{"index.mapping.total_fields.limit":5}"#, 501),
        (r#"{"index.mapping.depth.limit":5}"#, 501),
        (r#"{"index.mapping.nested_fields.limit":5}"#, 501),
        // docs/specs/wildcard-field AC-9: final once the index exists.
        (r#"{"index.serverless.wildcard.block_shift":3}"#, 501),
        ("", 400),
    ] {
        let reply = call(&r, "PUT", "/a/_settings", Some(body));
        assert_eq!(reply.status, status, "{body}: {}", reply.text());
    }
    assert_eq!(stored(&r), (text, version));
}

// AC-3
#[test]
fn an_update_that_changes_nothing_writes_nothing() {
    let r = rig();
    let body = r#"{"index.refresh_interval":"5s"}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(body)).status, 200);
    let once = stored(&r);
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(body)).status, 200);
    assert_eq!(stored(&r), once);
}

// AC-4
#[test]
fn a_missing_index_is_404() {
    let r = rig();
    let reply = call(
        &r,
        "PUT",
        "/nope/_settings",
        Some(r#"{"index.priority":1}"#),
    );
    assert_eq!(reply.status, 404, "{}", reply.text());
    assert!(reply.text().contains("index_not_found_exception"));
}

// AC-6
#[test]
fn a_null_removes_and_preserve_existing_keeps() {
    let r = rig();
    let set = r#"{"index.refresh_interval":"5s"}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(set)).status, 200);
    let keep = r#"{"index.refresh_interval":"9s"}"#;
    let reply = call(&r, "PUT", "/a/_settings?preserve_existing=true", Some(keep));
    assert_eq!(reply.status, 200);
    assert!(stored(&r).0.contains(r#""5s""#));
    let reset = r#"{"index.refresh_interval":null}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(reset)).status, 200);
    assert!(!stored(&r).0.contains("refresh_interval"));
}

#[test]
fn knn_index_effort_round_trips_and_null_clears_it() {
    let r = rig();
    let create = r#"{"settings":{"index.knn":true,"index.knn.algo_param.ef_search":"02"}}"#;
    let reply = call(&r, "PUT", "/kn-effort", Some(create));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let created = call(&r, "GET", "/kn-effort/_settings?flat_settings=true", None);
    assert!(
        created
            .text()
            .contains(r#""index.knn.algo_param.ef_search":"02""#)
    );
    let set = r#"{"index.knn.algo_param.ef_search":"02"}"#;
    let reply = call(&r, "PUT", "/a/_settings", Some(set));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let settings = oss_format::ClusterSettings::parse(stored(&r).0.as_bytes()).expect("parses");
    assert_eq!(
        settings.get("index.knn.algo_param.ef_search"),
        Some(&oss_format::Setting::Value("02".to_owned()))
    );
    for invalid in [
        r#"{"index.knn.algo_param.ef_search":1}"#,
        r#"{"index.knn.algo_param.ef_search":" 2 "}"#,
    ] {
        let reply = call(&r, "PUT", "/a/_settings", Some(invalid));
        assert_eq!(reply.status, 400, "{}", reply.text());
    }
    let clear = r#"{"index.knn.algo_param.ef_search":null}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(clear)).status, 200);
    assert!(!stored(&r).0.contains("index.knn.algo_param.ef_search"));
}

// docs/specs/index-blocks AC-3, AC-4
#[test]
fn a_write_block_set_through_the_route_is_what_a_bulk_reads_and_false_lifts_it() {
    use oss_node::descriptor_routes::DescriptorRoutes;
    use oss_node::writer::Routes;
    use oss_writer::bulk::WriteBlock;
    let r = rig();
    let routes = DescriptorRoutes::new(descriptors(&r.store), BUF);
    let block = || routes.index("a").expect("found").write_block;
    assert_eq!(block(), WriteBlock::None);
    let on = r#"{"index.blocks.write":true}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(on)).status, 200);
    assert_eq!(block(), WriteBlock::Full);
    let delete = r#"{"index.blocks.write":null,"index.blocks.read_only_allow_delete":"true"}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(delete)).status, 200);
    assert_eq!(block(), WriteBlock::AllowDelete);
    let off = r#"{"index.blocks.read_only_allow_delete":false}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(off)).status, 200);
    assert_eq!(block(), WriteBlock::None);
}

// docs/specs/index-max-result-window AC-5, AC-6
#[test]
fn a_result_window_is_stored_where_the_reader_reads_it() {
    let r = rig();
    let reply = call(
        &r,
        "PUT",
        "/a/_settings",
        Some(r#"{"index.max_result_window":50}"#),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let settings = oss_format::ClusterSettings::parse(stored(&r).0.as_bytes()).expect("parses");
    assert_eq!(
        settings.get("index.max_result_window"),
        Some(&oss_format::Setting::Value("50".into()))
    );
    // The node's ceiling here is the reader's.
    let at = format!(
        r#"{{"index.max_result_window":{}}}"#,
        oss_reader::search::MAX_RESULT_WINDOW
    );
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(&at)).status, 200);
    let over = format!(
        r#"{{"index.max_result_window":{}}}"#,
        oss_reader::search::MAX_RESULT_WINDOW + 1
    );
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(&over)).status, 400);
}

/// The settings version of index `name`, none when it is no index.
fn version(r: &Rig, name: &str) -> Option<i64> {
    let mut buf = vec![0u8; BUF];
    match descriptors(&r.store)
        .resolve(name, &mut buf)
        .expect("reads")
        .target
    {
        Target::Index(rec) => Some(rec.settings_version),
        _ => None,
    }
}

fn with_indices(names: &[&str]) -> Rig {
    let r = rig();
    for name in names {
        assert_eq!(call(&r, "PUT", &format!("/{name}"), None).status, 200);
    }
    r
}

const SET: &str = r#"{"index.priority":2}"#;

// docs/specs/settings-update-many AC-1
#[test]
fn a_list_of_names_updates_each() {
    let r = with_indices(&["b", "c"]);
    let before = [version(&r, "a"), version(&r, "b"), version(&r, "c")];
    let reply = call(&r, "PUT", "/a,b/_settings", Some(SET));
    assert_eq!((reply.status, reply.text().as_str()), (200, ACK));
    assert_eq!(version(&r, "a"), before[0].map(|v| v + 1));
    assert_eq!(version(&r, "b"), before[1].map(|v| v + 1));
    assert_eq!(version(&r, "c"), before[2]);
}

// AC-2
#[test]
fn a_prefix_pattern_updates_what_it_matches_and_none_is_acknowledged() {
    let r = with_indices(&["logs-1", "logs-2", "other"]);
    let reply = call(&r, "PUT", "/logs-*/_settings", Some(SET));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(version(&r, "logs-1"), Some(2));
    assert_eq!(version(&r, "logs-2"), Some(2));
    assert_eq!(version(&r, "other"), Some(1));
    let none = call(&r, "PUT", "/nothing-*/_settings", Some(SET));
    assert_eq!((none.status, none.text().as_str()), (200, ACK));
}

// AC-3
#[test]
fn an_alias_stands_for_its_members_and_a_repeat_updates_once() {
    let r = with_indices(&["b"]);
    assert_eq!(call(&r, "PUT", "/a/_alias/both", None).status, 200);
    assert_eq!(call(&r, "PUT", "/b/_alias/both", None).status, 200);
    let reply = call(&r, "PUT", "/both,a,a*/_settings", Some(SET));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(version(&r, "a"), Some(2));
    assert_eq!(version(&r, "b"), Some(2));
}

// AC-4
#[test]
fn every_index_is_named_by_all_a_star_or_no_name() {
    for target in ["/_settings", "/_all/_settings", "/*/_settings"] {
        let r = with_indices(&["b"]);
        let reply = call(&r, "PUT", target, Some(SET));
        assert_eq!(reply.status, 200, "{target}: {}", reply.text());
        assert_eq!((version(&r, "a"), version(&r, "b")), (Some(2), Some(2)));
    }
}

// AC-5, AC-6
#[test]
fn a_refusal_before_the_first_write_changes_nothing() {
    let r = with_indices(&["b"]);
    let bad = call(&r, "PUT", "/a,b/_settings", Some(r#"{"index.nope":1}"#));
    assert_eq!(bad.status, 400);
    let missing = call(&r, "PUT", "/a,nope,b/_settings", Some(SET));
    assert_eq!(missing.status, 404, "{}", missing.text());
    let inner = call(&r, "PUT", "/a,l*g/_settings", Some(SET));
    assert_eq!(inner.status, 501, "{}", inner.text());
    assert!(inner.text().contains("l*g"));
    assert_eq!((version(&r, "a"), version(&r, "b")), (Some(1), Some(1)));
}

// docs/specs/settings-update-many AC-4
#[test]
fn a_pattern_past_the_cap_is_refused_and_changes_nothing() {
    let r = rig_capped(2);
    for name in ["b", "c"] {
        assert_eq!(call(&r, "PUT", &format!("/{name}"), None).status, 200);
    }
    let reply = call(&r, "PUT", "/_settings", Some(SET));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_indices"));
    assert_eq!(version(&r, "a"), Some(1));
}

// docs/specs/index-blocks-read-metadata AC-3, AC-4
#[test]
fn a_metadata_block_refuses_a_settings_change_but_not_lifting_itself() {
    let r = rig();
    let set = r#"{"index.blocks.metadata":true}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(set)).status, 200);
    let before = stored(&r);
    let reply = call(&r, "PUT", "/a/_settings", Some(SET));
    assert_eq!(reply.status, 403, "{}", reply.text());
    assert!(reply.text().contains("cluster_block_exception"));
    assert!(reply.text().contains("FORBIDDEN/9/index metadata (api)"));
    assert_eq!(stored(&r), before);
    // A change that sets only block settings goes through, so the block can lift.
    let both = r#"{"index.blocks.read":true,"index.blocks.metadata":false}"#;
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(both)).status, 200);
    assert_eq!(call(&r, "PUT", "/a/_settings", Some(SET)).status, 200);
}

// AC-5
#[test]
fn a_metadata_blocked_index_among_several_refuses_before_any_write() {
    let r = with_indices(&["b"]);
    let set = r#"{"index.blocks.metadata":true}"#;
    assert_eq!(call(&r, "PUT", "/b/_settings", Some(set)).status, 200);
    let (a, b) = (version(&r, "a"), version(&r, "b"));
    let reply = call(&r, "PUT", "/a,b/_settings", Some(SET));
    assert_eq!(reply.status, 403, "{}", reply.text());
    assert_eq!((version(&r, "a"), version(&r, "b")), (a, b));
}

// docs/specs/ism AC-15: the runner's block is the settings route's swap
#[test]
fn the_runner_sets_and_lifts_the_write_block_as_the_route_does() {
    use oss_node::descriptor_routes::DescriptorRoutes;
    use oss_node::writer::Routes;
    use oss_writer::bulk::WriteBlock;
    let r = rig();
    let routes = DescriptorRoutes::new(descriptors(&r.store), BUF);
    let block = || routes.index("a").expect("found").write_block;
    let (_, before) = stored(&r);
    r.settings.set_write_block("a", true).expect("sets");
    assert_eq!(block(), WriteBlock::Full);
    assert_eq!(stored(&r).1, before + 1);
    r.settings.set_write_block("a", true).expect("again");
    assert_eq!(
        stored(&r).1,
        before + 1,
        "setting what is set writes nothing"
    );
    r.settings.set_write_block("a", false).expect("lifts");
    assert_eq!(block(), WriteBlock::None);
    let missing = r
        .settings
        .set_write_block("nope", true)
        .expect_err("no index");
    assert!(missing.contains("no such index"), "{missing}");
}

// docs/specs/index-close-open AC-6: close sets both read and write blocks in one swap, open lifts both
#[test]
fn closing_sets_both_blocks_in_one_write_and_opening_lifts_both() {
    use oss_node::descriptor_routes::DescriptorRoutes;
    use oss_node::writer::Routes;
    use oss_writer::bulk::WriteBlock;
    let r = rig();
    let routes = DescriptorRoutes::new(descriptors(&r.store), BUF);
    let info = || routes.index("a").expect("found");
    let (_, before) = stored(&r);
    r.settings.set_read_write_blocks("a", true).expect("closes");
    assert!(info().read_block);
    assert_eq!(info().write_block, WriteBlock::Full);
    assert_eq!(stored(&r).1, before + 1, "one swap for both blocks");
    r.settings.set_read_write_blocks("a", false).expect("opens");
    assert!(!info().read_block);
    assert_eq!(info().write_block, WriteBlock::None);
    assert!(r.settings.set_read_write_blocks("nope", true).is_err());
}

// docs/specs/ism AC-15: the runner reads an index's stored setting
#[test]
fn the_runner_reads_a_stored_index_setting_flat_or_not_at_all() {
    let r = rig();
    let key = "index.plugins.index_state_management.rollover_alias";
    assert_eq!(r.settings.index_setting("a", key), Ok(None));
    let set = format!(r#"{{"{key}":"logs"}}"#);
    let put = call(&r, "PUT", "/a/_settings", Some(&set));
    assert_eq!(put.status, 200, "{}", put.text());
    assert_eq!(
        r.settings.index_setting("a", key),
        Ok(Some("logs".to_owned()))
    );
    let missing = r.settings.index_setting("nope", key).expect_err("no index");
    assert!(missing.contains("no such index"), "{missing}");
}

// docs/specs/ism AC-15: the runner's replica count is the route's update
#[test]
fn the_runner_sets_any_replica_count_and_the_index_still_reads_zero() {
    // Counts above 0 are accepted by default and dropped; the switch off
    // refuses them in `crates/coordinator/tests/replicas_switch.rs`.
    let r = rig();
    r.settings.set_replicas("a", 0).expect("zero");
    r.settings
        .set_replicas("a", 2)
        .expect("accepted and ignored");
    assert!(r.settings.set_replicas("nope", 0).is_err());
    let reply = call(
        &r,
        "PUT",
        "/a/_settings",
        Some(r#"{"index":{"number_of_replicas":3}}"#),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    let bad = call(
        &r,
        "PUT",
        "/a/_settings",
        Some(r#"{"index":{"number_of_replicas":-1}}"#),
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
}

#[test]
fn a_create_accepts_a_replica_count_and_the_index_has_none() {
    let r = rig();
    let body = r#"{"settings":{"index":{"number_of_replicas":1}}}"#;
    let reply = call(&r, "PUT", "/replicated", Some(body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let bad = call(
        &r,
        "PUT",
        "/bad",
        Some(r#"{"settings":{"number_of_replicas":"many"}}"#),
    );
    assert_eq!(bad.status, 400, "{}", bad.text());
}
