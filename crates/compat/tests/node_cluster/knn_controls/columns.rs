//! JSON replay sorts keys; compare parser error text independently of locations.

use super::*;
use oss_compat::{Rule, pointer::Pointer};

pub(super) const FIXTURE: &str = "knn query options on the lucene engine";
const FIELDS: &[&str] = &[
    "/error/reason",
    "/error/caused_by/reason",
    "/error/root_cause/0/reason",
    "/error/caused_by/col",
    "/error/root_cause/0/col",
];

pub(super) fn applies(name: &str) -> bool {
    matches!(
        name,
        "ef_search string"
            | "ef_search float"
            | "method_parameters empty"
            | "method_parameters not an object"
            | "rescore unknown key"
            | "rescore string"
            | "expand_nested_docs string"
    )
}

fn without_location(reason: &str) -> &str {
    if let Some((position, rest)) = reason.strip_prefix('[').and_then(|s| s.split_once("] "))
        && let Some((line, column)) = position.split_once(':')
        && line.parse::<usize>().is_ok()
        && column.parse::<usize>().is_ok()
    {
        rest
    } else {
        reason
    }
}

pub(super) fn normalise(fixture: &mut Fixture) {
    assert_eq!(fixture.name, FIXTURE);
    for step in fixture.steps.iter_mut().filter(|step| applies(&step.name)) {
        let body = step.response.as_ref().unwrap().body.as_ref().unwrap();
        for field in FIELDS {
            let Some(value) = body.pointer(field) else {
                continue;
            };
            if value.is_number() || value.as_str().is_some_and(|s| without_location(s) != s) {
                step.normalise.push(Rule {
                    pointer: Pointer::parse(&format!("/body{field}")).unwrap(),
                    reason: "replay sorts JSON keys; the target separately asserts identical error text after removing only numeric parser locations".into(),
                });
            }
        }
    }
}

pub(super) fn check(recorded: &Response, actual: &Response) {
    assert_eq!(actual.status, recorded.status);
    let expected = recorded.body.as_ref().unwrap();
    let actual = actual.body.as_ref().unwrap();
    for field in FIELDS {
        if let Some(reason) = expected.pointer(field).and_then(|v| v.as_str()) {
            let got = actual.pointer(field).and_then(|v| v.as_str()).unwrap();
            assert_eq!(without_location(got), without_location(reason), "{field}");
        }
    }
}
