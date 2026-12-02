//! docs/specs/resolve-index: `_resolve/index` answers the indices, aliases
//! and data streams a name, a list or a prefix pattern stands for, refuses
//! what it does not serve before any request, and costs one read a name.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use std::borrow::Cow;

use cluster_support::{BUF, Rig, get, index, rig, sent};
use oss_blob::S3Op;
use oss_format::{AliasRecord, IndexRecord};
use oss_testkit::budget;
use serde_json::{Value, json};

fn hinted(r: &Rig, name: &str, aliased_by: &[&str]) {
    let uuid = format!("{name}-uuid");
    let mut record = IndexRecord::new(name, &uuid, 1);
    record.aliased_by = aliased_by.iter().map(|a| Cow::Borrowed(*a)).collect();
    r.descriptors
        .create(&record, 1, &mut vec![0u8; BUF])
        .expect("created");
}

fn alias(r: &Rig, record: &AliasRecord<'_>) {
    r.descriptors
        .create_alias(record, 1, &mut vec![0u8; BUF])
        .expect("alias");
}

fn stream<'a>(name: &'a str, members: &[&'a str]) -> AliasRecord<'a> {
    let mut record = AliasRecord::new(name, members);
    record.data_stream = true;
    record.generation = 3;
    record.timestamp_field = Some(Cow::Borrowed("ts"));
    record
}

fn body(r: &Rig, target: &str) -> Value {
    let reply = get(r, target);
    assert_eq!(reply.status, 200, "{target}: {}", reply.text());
    serde_json::from_str(&reply.text()).expect("json")
}

/// Two indices behind an alias, two behind a data stream, and one alone.
fn fleet(r: &Rig) {
    hinted(r, "logs-a", &["logs"]);
    hinted(r, "logs-b", &["logs", "stale"]);
    hinted(r, ".ds-m-000001", &["m"]);
    hinted(r, ".ds-m-000002", &["m"]);
    index(r, "other", 1);
    alias(r, &AliasRecord::new("logs", &["logs-b", "logs-a"]));
    // A hint whose alias no longer names the index is not an alias of it.
    alias(r, &AliasRecord::new("stale", &["other"]));
    alias(r, &stream("m", &[".ds-m-000001", ".ds-m-000002"]));
}

#[test]
fn a_name_an_alias_and_a_stream_answer_as_stock_does() {
    let r = rig();
    fleet(&r);
    assert_eq!(
        body(&r, "/_resolve/index/logs-b"),
        json!({
            "indices": [{"name": "logs-b", "attributes": ["open"], "aliases": ["logs"]}],
            "aliases": [],
            "data_streams": [],
        })
    );
    assert_eq!(
        body(&r, "/_resolve/index/logs"),
        json!({
            "indices": [],
            "aliases": [{"name": "logs", "indices": ["logs-a", "logs-b"]}],
            "data_streams": [],
        })
    );
    assert_eq!(
        body(&r, "/_resolve/index/m"),
        json!({
            "indices": [],
            "aliases": [],
            "data_streams": [{
                "name": "m",
                "backing_indices": [".ds-m-000001", ".ds-m-000002"],
                "timestamp_field": "ts",
            }],
        })
    );
    assert_eq!(
        body(&r, "/_resolve/index/.ds-m-000001")["indices"],
        json!([{"name": ".ds-m-000001", "attributes": ["open"], "data_stream": "m"}])
    );
}

#[test]
fn a_list_and_a_prefix_pattern_answer_every_name_once_sorted() {
    let r = rig();
    fleet(&r);
    let listed = body(&r, "/_resolve/index/other,logs,logs-a,other");
    let names = |v: &Value, key: &str| -> Vec<String> {
        v[key]
            .as_array()
            .expect("list")
            .iter()
            .map(|e| e["name"].as_str().expect("name").to_owned())
            .collect()
    };
    assert_eq!(names(&listed, "indices"), ["logs-a", "other"]);
    assert_eq!(names(&listed, "aliases"), ["logs"]);
    let pattern = body(&r, "/_resolve/index/logs*");
    assert_eq!(names(&pattern, "indices"), ["logs-a", "logs-b"]);
    assert_eq!(names(&pattern, "aliases"), ["logs"]);
    for all in ["*", "_all"] {
        let every = body(&r, &format!("/_resolve/index/{all}"));
        assert_eq!(
            names(&every, "indices"),
            [".ds-m-000001", ".ds-m-000002", "logs-a", "logs-b", "other"],
            "{all}"
        );
        assert_eq!(names(&every, "aliases"), ["logs", "stale"], "{all}");
        assert_eq!(names(&every, "data_streams"), ["m"], "{all}");
    }
    // A hint that names an index is no alias, and that index still answers.
    hinted(&r, "x", &["other"]);
    assert_eq!(
        names(&body(&r, "/_resolve/index/x,other"), "indices"),
        ["other", "x"]
    );
    // A pattern that matches nothing is an empty answer, not a refusal.
    assert_eq!(
        body(&r, "/_resolve/index/nothing*"),
        json!({"indices": [], "aliases": [], "data_streams": []})
    );
    // Wildcards that reach no open index match nothing; names still answer.
    let closed = body(&r, "/_resolve/index/logs*,other?expand_wildcards=closed");
    assert_eq!(names(&closed, "indices"), ["other"]);
    assert!(closed["aliases"].as_array().expect("list").is_empty());
    assert_eq!(
        names(
            &body(&r, "/_resolve/index/o*?expand_wildcards=open,hidden"),
            "indices"
        ),
        ["other"]
    );
}

#[test]
fn a_missing_name_is_skipped_and_a_form_not_served_is_refused() {
    let r = rig();
    index(&r, "other", 1);
    // Stock skips a name it cannot find, and one no index can have.
    for target in [
        "/_resolve/index/other,nope",
        "/_resolve/index/other,Upper",
        "/_resolve/index/other,%7Bx*",
    ] {
        assert_eq!(
            body(&r, target),
            json!({
                "indices": [{"name": "other", "attributes": ["open"]}],
                "aliases": [],
                "data_streams": [],
            }),
            "{target}"
        );
    }
    for (target, status, words) in [
        (
            "/_resolve/index/*ther",
            400,
            "only a trailing-wildcard pattern",
        ),
        (
            "/_resolve/index/o%3Fher",
            400,
            "only a trailing-wildcard pattern",
        ),
        (
            "/_resolve/index/-other",
            400,
            "an exclusion is not supported",
        ),
        ("/_resolve/index/remote:other", 501, "remote cluster"),
        (
            "/_resolve/index/other?expand_wildcards=sideways",
            400,
            "WildcardStates.SIDEWAYS",
        ),
        (
            "/_resolve/index/other?ignore_unavailable=true",
            400,
            "ignore_unavailable",
        ),
    ] {
        let (reply, asked) = sent(&r, || get(&r, target));
        assert_eq!(reply.status, status, "{target}: {}", reply.text());
        assert!(reply.text().contains(words), "{target}: {}", reply.text());
        assert!(asked.is_empty(), "{target} asked the store: {asked:?}");
    }
    let many: Vec<String> = (0..101).map(|i| format!("i{i}")).collect();
    let (reply, asked) = sent(&r, || {
        get(&r, &format!("/_resolve/index/{}", many.join(",")))
    });
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(asked.is_empty(), "{asked:?}");
}

#[test]
fn the_match_cap_holds_for_the_request_not_each_pattern() {
    let r = rig();
    for i in 0..60 {
        index(&r, &format!("a{i:02}"), 1);
        index(&r, &format!("b{i:02}"), 1);
    }
    let one = get(&r, "/_resolve/index/a*");
    assert_eq!(one.status, 200, "{}", one.text());
    let (two, asked) = sent(&r, || get(&r, "/_resolve/index/a*,b*"));
    assert_eq!(two.status, 400, "{}", two.text());
    assert!(two.text().contains("too_many_indices"), "{}", two.text());
    // Refused at the second listing, which reads at most the 40 names left
    // under the cap and one more to tell live names from deleted ones, before
    // any name is resolved.
    let gets: u64 = asked
        .iter()
        .filter(|(op, _)| *op == S3Op::Get)
        .map(|(_, n)| n)
        .sum();
    assert!(gets <= 41, "{asked:?}");
}

#[test]
fn a_name_costs_one_read_and_each_alias_it_names_one_more() {
    let r = rig();
    fleet(&r);
    for named in ["logs", "m"] {
        let (_, read) = sent(&r, || get(&r, &format!("/_resolve/index/{named}")));
        assert_eq!(read, [(S3Op::Get, 1)], "{named} read once");
    }
    let (_, alone) = sent(&r, || get(&r, "/_resolve/index/other"));
    assert_eq!(alone, [(S3Op::Get, 1)], "an index with no alias");
    let (_, aliased) = sent(&r, || get(&r, "/_resolve/index/logs-b"));
    assert_eq!(aliased, [(S3Op::Get, 3)], "the index and its two hints");
    // An alias read once a request, however many members name it.
    let (_, both) = sent(&r, || get(&r, "/_resolve/index/logs-a,logs-b,logs"));
    assert_eq!(both, [(S3Op::Get, 2 + 2)], "two indices, two aliases");
    // A pattern adds one LIST to what its names cost.
    let (_, pattern) = sent(&r, || get(&r, "/_resolve/index/logs*"));
    // The alias, the two indices, and the stale hint of one of them.
    assert_eq!(pattern, [(S3Op::Get, 4), (S3Op::List, 1)], "{pattern:?}");
    budget::check(
        "resolve.pattern.requests",
        pattern.iter().map(|(_, n)| n).sum(),
        "a pattern over an alias, its two indices and a stale hint",
    );
}
