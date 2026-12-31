//! Every case Java recorded (`tests/fixtures/recorded.txt`, from
//! `cases.txt` by `MappingRecordings.java`): the existing mapping as Java
//! recovers and writes it, then each update's merged bytes, whether they
//! changed, or Java's exception class and message. An `update!` is one this
//! port refuses as unsupported.

use oss_doc::mapping::json::{self, Json};

use crate::ctx::IndexContext;
use crate::error::{Failure, Kind};
use crate::mapping::{Mapping, SINGLE_MAPPING_NAME, Source};

const CASES: &str = include_str!("../tests/fixtures/cases.txt");
const RECORDED: &str = include_str!("../tests/fixtures/recorded.txt");

#[derive(Default)]
struct Case {
    name: String,
    settings: String,
    existing: Option<String>,
    /// Each update, and whether the port refuses it.
    updates: Vec<(String, bool)>,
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
            "update" => case.updates.push((rest.to_owned(), false)),
            "update!" => case.updates.push((rest.to_owned(), true)),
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
fn flat(prefix: &str, v: &Json, out: &mut Vec<(String, String)>) {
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
            for item in items {
                flat(prefix, item, out);
            }
        }
        other => out.push((prefix.to_owned(), other.java_string())),
    }
}

fn context(settings: &str) -> IndexContext {
    let mut pairs = Vec::new();
    flat("", &json::parse(settings.as_bytes()).unwrap(), &mut pairs);
    IndexContext::from_settings("idx", pairs.iter().map(|(k, v)| (k.as_str(), v.as_str()))).unwrap()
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

fn source(text: &str) -> Json {
    json::parse(text.as_bytes()).unwrap()
}

/// One update over `existing`, as the put mapping task runs it.
fn apply(
    ctx: &IndexContext,
    existing: Option<&Mapping>,
    update: &str,
) -> Result<(Mapping, bool), Failure> {
    let existing_type = existing.map(|m| m.type_name().to_owned());
    let parsed = Mapping::parse(
        ctx,
        SINGLE_MAPPING_NAME,
        existing_type.as_deref(),
        &source(update),
        Source::Update,
    )?;
    match existing {
        Some(e) => {
            e.merge(ctx, &parsed)?;
            let merged = e.merge(ctx, &parsed)?.settle(ctx, Source::Update)?;
            let changed = merged.source(ctx) != e.source(ctx);
            Ok((merged, changed))
        }
        None => Ok((parsed.settle(ctx, Source::Update)?, true)),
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
    let mut checked = 0;
    for (case, (name, lines)) in cases.iter().zip(&recorded) {
        assert_eq!(&case.name, name);
        let ctx = context(&case.settings);
        let mut lines = lines.iter();
        let mut current = None;
        if let Some(existing) = &case.existing {
            let line = lines.next().unwrap();
            let recovered = Mapping::parse(
                &ctx,
                SINGLE_MAPPING_NAME,
                None,
                &source(existing),
                Source::Existing,
            )
            .and_then(|m| m.settle(&ctx, Source::Existing));
            match recovered {
                Ok(m) => {
                    assert_eq!(
                        line,
                        &format!("existing_out {}", m.source(&ctx)),
                        "case {name}"
                    );
                    current = Some(m);
                }
                Err(e) => assert_eq!(
                    line,
                    &format!("existing_error {}", describe(&e)),
                    "case {name}"
                ),
            }
        }
        for (update, refused) in &case.updates {
            let line = lines.next().unwrap();
            let result = apply(&ctx, current.as_ref(), update);
            if *refused {
                let err = result
                    .err()
                    .unwrap_or_else(|| panic!("case {name}: {update} should be refused"));
                assert_eq!(err.kind, Kind::Unsupported, "case {name}: {update}: {err}");
                continue;
            }
            match result {
                Ok((merged, changed)) => {
                    let got = format!("merged {} {}", u8::from(changed), merged.source(&ctx));
                    assert_eq!(line, &got, "case {name}: {update}");
                    current = Some(merged);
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
    assert!(checked > 100, "only {checked} updates checked");
}
