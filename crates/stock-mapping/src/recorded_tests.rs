//! Every case Java recorded (`tests/fixtures/recorded.txt`, from
//! `cases.txt` by `MappingRecordings.java`), replayed through
//! [`put_mapping`] as the leader runs it: the index's stored mapping
//! recovered (checked against Java's), then each update over the index
//! metadata the one before published, its merged bytes, whether they
//! changed, or Java's exception class and message. An `update!` is one
//! this port refuses as unsupported; a `doc` is a document a data node
//! indexed, replayed as the dynamic update Java derived from it.
//!
//! Compiled only under `#[cfg(test)]` from the crate root.

use oss_doc::mapping::json::{self, Json};
use oss_stock_cluster_state::SettingValue;
use oss_stock_cluster_state::metadata::index::IndexMetadata;

use crate::error::{Failure, Kind};
use crate::service::tests::{index, source_of};
use crate::service::{context_of, put_mapping, recover};

const CASES: &str = include_str!("../tests/fixtures/cases.txt");
const RECORDED: &str = include_str!("../tests/fixtures/recorded.txt");

/// The bound the replay runs with.
const LIMIT: usize = 1 << 20;

/// One step of a case.
enum Step {
    /// An update, and whether the port refuses it.
    Update(String, bool),
    /// A document; its update is recorded.
    Doc,
}

#[derive(Default)]
struct Case {
    name: String,
    settings: String,
    existing: Option<String>,
    steps: Vec<Step>,
}

fn cases() -> Vec<Case> {
    let mut out = Vec::new();
    let mut case = Case::default();
    for line in CASES
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "case" => {
                case = Case {
                    name: rest.to_owned(),
                    settings: "{}".to_owned(),
                    ..Case::default()
                };
            }
            "settings" => case.settings = rest.to_owned(),
            "existing" => case.existing = Some(rest.to_owned()),
            "update" => case.steps.push(Step::Update(rest.to_owned(), false)),
            "update!" => case.steps.push(Step::Update(rest.to_owned(), true)),
            "doc" => case.steps.push(Step::Doc),
            "end" => out.push(std::mem::take(&mut case)),
            other => panic!("unknown line {other}"),
        }
    }
    out
}

/// The recorded lines of each case, by name.
fn recorded() -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in RECORDED.lines() {
        if let Some(name) = line.strip_prefix("case ") {
            out.push((name.to_owned(), Vec::new()));
        } else if line != "end" {
            out.last_mut().unwrap().1.push(line.to_owned());
        }
    }
    out
}

/// Flat settings from a JSON object: nested keys joined by dots, a list
/// as its items under the one key.
fn flat(prefix: &str, v: &Json, out: &mut Vec<(String, SettingValue)>) {
    match v {
        Json::Obj(members) => {
            for (k, child) in members {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flat(&key, child, out);
            }
        }
        Json::Arr(items) => {
            let items = items.iter().map(Json::java_string).collect();
            out.push((prefix.to_owned(), SettingValue::List(items)));
        }
        other => out.push((prefix.to_owned(), SettingValue::String(other.java_string()))),
    }
}

fn metadata(settings: &str, mapping: Option<&str>) -> IndexMetadata {
    let mut pairs = Vec::new();
    flat("", &json::parse(settings.as_bytes()).unwrap(), &mut pairs);
    let pairs: Vec<(&str, SettingValue)> =
        pairs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    index("idx", &pairs, mapping)
}

/// `describe(e)` in the recorder: the class and the escaped message.
fn describe(f: &Failure) -> String {
    let message = f
        .message
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("{} {message}", f.kind.java_name())
}

/// The mapping `index` holds, as Java recovers and writes it.
fn recovered(index: &IndexMetadata) -> Result<String, Failure> {
    let (type_name, stored) = index.mappings.iter().next().unwrap();
    let mut ctx = context_of(index)?;
    let r = recover(&mut ctx, type_name, stored, LIMIT)?;
    Ok(r.mapping.source(&ctx).into_owned())
}

/// One update over `current`: the line Java would record, and the index
/// metadata after it.
fn apply(current: &IndexMetadata, update: &str) -> Result<(String, IndexMetadata), Failure> {
    match put_mapping(&[current], update.as_bytes(), LIMIT)? {
        None => Ok((format!("merged 0 {}", recovered(current)?), current.clone())),
        Some(applied) => {
            let one = &applied[0];
            assert!(one.changed);
            let line = format!("merged 1 {}", source_of(one));
            Ok((line, one.index.clone()))
        }
    }
}

#[test]
fn every_recorded_case_merges_as_java_did() {
    let recorded = recorded();
    let cases = cases();
    assert_eq!(
        cases.len(),
        recorded.len(),
        "re-run the recorder after editing cases.txt"
    );
    let (mut checked, mut docs) = (0, 0);
    for (case, (name, lines)) in cases.iter().zip(&recorded) {
        assert_eq!(&case.name, name);
        let mut lines = lines.iter();
        let mut current = metadata(&case.settings, case.existing.as_deref());
        if case.existing.is_some() {
            let line = lines.next().unwrap();
            let got = recovered(&current).map(|s| format!("existing_out {s}"));
            match got {
                Ok(got) => assert_eq!(line, &got, "case {name}"),
                Err(e) => {
                    assert!(line.starts_with("existing_error "), "case {name}: {e}");
                    assert_eq!(e.kind, Kind::Unsupported, "case {name}: {e}");
                    continue;
                }
            }
        }
        for step in &case.steps {
            let (update, refused) = match step {
                Step::Update(update, refused) => (update.clone(), *refused),
                Step::Doc => {
                    let line = lines.next().unwrap();
                    match line.strip_prefix("doc_update ") {
                        Some("none") => continue,
                        Some(update) => {
                            docs += 1;
                            (update.to_owned(), false)
                        }
                        None => continue,
                    }
                }
            };
            let line = lines.next().unwrap();
            let result = apply(&current, &update);
            if refused {
                let err = result
                    .err()
                    .unwrap_or_else(|| panic!("case {name}: {update} should be refused"));
                assert_eq!(err.kind, Kind::Unsupported, "case {name}: {update}: {err}");
                continue;
            }
            match result {
                Ok((got, next)) => {
                    assert_eq!(line, &got, "case {name}: {update}");
                    current = next;
                }
                Err(e) => assert_eq!(
                    line,
                    &format!("error {}", describe(&e)),
                    "case {name}: {update}"
                ),
            }
            checked += 1;
        }
    }
    assert!(checked > 150, "only {checked} updates checked");
    assert!(docs >= 7, "only {docs} document updates checked");
}
