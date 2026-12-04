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
