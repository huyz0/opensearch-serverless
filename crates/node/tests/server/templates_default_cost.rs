//! docs/specs/templates-default-on AC-1: what turning index templates
//! on adds to a create, on the one assembled node and with nothing stored.

#![cfg(all(feature = "reader", feature = "writer"))]
#![allow(clippy::arithmetic_side_effects)] // ARITH: request counts in a test

use crate::assemble::{call, config, start_with};

use oss_blob::{BlobStore, S3Op};
use oss_node::assemble::Config;
use oss_testkit::budget;

fn requests(on: bool, step: impl Fn(&dyn Fn(&str, &str, Option<&str>) -> u64)) {
    let node = Config {
        index_templates: on,
        ..config()
    };
    let (r, store) = start_with(node, 256 << 20);
    let total = || -> u64 { S3Op::ALL.iter().map(|op| store.meter().count(*op)).sum() };
    let spent = |method: &str, target: &str, body: Option<&str>| {
        let before = total();
        let reply = call(&r, method, target, body);
        assert!(reply.status < 500, "{target}: {}", reply.text());
        total() - before
    };
    step(&spent);
    assert_eq!(store.meter().count(S3Op::List), 0, "no LIST");
}

// AC-1
#[test]
fn a_create_with_templates_on_costs_one_marker_get_more() {
    let measure = |on: bool| {
        let cost = std::cell::Cell::new(0);
        requests(on, |spent| cost.set(spent("PUT", "/fresh", None)));
        cost.get()
    };
    let (off, on) = (measure(false), measure(true));
    budget::check(
        "index.create.templates.requests",
        on - off,
        "a create with templates on, none stored, over a create with them off",
    );
}

/// Requests a bulk of one item costs with ingest pipelines `on`, naming
/// `pipeline` when set, after a stored pipeline `p` and an index exist.
fn bulk_requests(on: bool, pipeline: Option<&str>) -> u64 {
    let node = Config {
        ingest_pipelines: on,
        ..config()
    };
    let (r, store) = start_with(node, 256 << 20);
    let setup = |m: &str, t: &str, b: Option<&str>| {
        let reply = call(&r, m, t, b);
        assert!(reply.status < 300 || !on, "{t}: {}", reply.text());
    };
    setup(
        "PUT",
        "/_ingest/pipeline/p",
        Some(r#"{"processors":[{"set":{"field":"n","value":1}}]}"#),
    );
    setup("PUT", "/docs", None);
    let total = || -> u64 { S3Op::ALL.iter().map(|op| store.meter().count(*op)).sum() };
    let action = match pipeline {
        Some(p) => format!("{{\"index\":{{\"_id\":\"1\",\"pipeline\":\"{p}\"}}}}\n{{\"a\":1}}\n"),
        None => "{\"index\":{\"_id\":\"1\"}}\n{\"a\":1}\n".to_owned(),
    };
    let before = total();
    let reply = call(&r, "POST", "/docs/_bulk", Some(&action));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(store.meter().count(S3Op::List), 0, "no LIST");
    total() - before
}

// AC-4
#[test]
fn a_bulk_that_names_no_pipeline_costs_nothing_more_and_one_that_does_one_get() {
    let unnamed = bulk_requests(true, None).saturating_sub(bulk_requests(false, None));
    budget::check(
        "bulk.pipelines.unnamed.requests",
        unnamed,
        "an unnamed bulk with pipelines on over the same bulk with them off",
    );
    let named = bulk_requests(true, Some("p")).saturating_sub(bulk_requests(true, None));
    budget::check(
        "bulk.pipelines.named.requests",
        named,
        "a bulk naming a stored pipeline over an unnamed one",
    );
}
