//! The settings service's own calls, as the index state management runner
//! and index close and open make them: the blocks, a stored setting and a
//! replica count, each through the route's merge and swap.

use super::*;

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
    // refuses them in `crates/coordinator/tests/it/replicas_switch.rs`.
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
