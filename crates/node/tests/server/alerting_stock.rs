//! docs/specs/alerting AC-14: the monitor routes replayed against the stock
//! 3.10.0 recording (`fixtures/stock-plugins/alerting.json`).

use crate::alerting_routes::{Rig, rig, send};

use serde_json::Value;
use std::collections::HashMap;

/// The steps replayed: the monitor's own routes, the legacy prefix and the
/// deletes. The rest need a search, the runner or alerts.
fn replayed(i: usize) -> bool {
    i <= 31
        || (33..=37).contains(&i)
        || (38..=40).contains(&i)
        || (41..=50).contains(&i)
        || (51..=52).contains(&i)
        || (55..=68).contains(&i)
}

/// `<volatile>` and `<label>` match anything.
fn is_placeholder(s: &str) -> bool {
    s.starts_with('<') && s.ends_with('>') && !s.contains(' ')
}

/// A label inside longer text stands for the id captured under it.
fn expand(text: &str, labels: &HashMap<String, String>) -> String {
    labels
        .iter()
        .fold(text.to_owned(), |t, (k, v)| t.replace(&format!("<{k}>"), v))
}

/// `want` with each `<n>` standing for a run of digits matches `got`.
fn counted(want: &str, got: &str) -> bool {
    let mut rest = got;
    for (i, piece) in want.split("<n>").enumerate() {
        if i > 0 {
            let digits = rest.chars().take_while(char::is_ascii_digit).count();
            if digits == 0 {
                return false;
            }
            rest = &rest[digits..];
        }
        match rest.strip_prefix(piece) {
            Some(r) => rest = r,
            None => return false,
        }
    }
    rest.is_empty()
}

fn is_captured(placeholder: &str, labels: &HashMap<String, String>) -> bool {
    placeholder
        .strip_prefix('<')
        .and_then(|p| p.strip_suffix('>'))
        .is_some_and(|label| labels.contains_key(label))
}

fn diff(
    want: &Value,
    got: &Value,
    path: &str,
    labels: &HashMap<String, String>,
    out: &mut Vec<String>,
) {
    match (want, got) {
        (Value::String(w), _) if is_placeholder(w) && !is_captured(w, labels) => {}
        (Value::String(w), Value::String(g)) if w.contains('<') && expand(w, labels) == *g => {}
        (Value::String(w), Value::String(g))
            if w.contains("<n>") && counted(&expand(w, labels), g) => {}
        (Value::Object(w), Value::Object(g)) => {
            let keys: Vec<String> = w.keys().map(|k| expand(k, labels)).collect();
            for ((k, v), key) in w.iter().zip(&keys) {
                match g.get(key) {
                    Some(x) => diff(v, x, &format!("{path}.{k}"), labels, out),
                    None => out.push(format!("{path}.{k}: missing")),
                }
            }
            for k in g.keys().filter(|k| !keys.contains(k)) {
                out.push(format!("{path}.{k}: extra"));
            }
        }
        (Value::Array(w), Value::Array(g)) if w.len() == g.len() => {
            for (i, (a, b)) in w.iter().zip(g).enumerate() {
                diff(a, b, &format!("{path}[{i}]"), labels, out);
            }
        }
        _ if want == got => {}
        _ => out.push(format!("{path}: wanted {want}, got {got}")),
    }
}

fn fixture(file: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/stock-plugins/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    let file = std::fs::File::open(path).expect("fixture");
    serde_json::from_reader(std::io::BufReader::new(file)).expect("json")
}

/// The ids a step's answer carries under a `<label>` in the recording: later
/// steps write them as `{label}`. A document's `_id` and the first alert's
/// `id` are captured.
fn captured(step: &Value, got: &Value) -> Vec<(String, String)> {
    let at = |want: &Value, have: &Value| {
        let label = want.as_str()?.strip_prefix('<')?.strip_suffix('>')?;
        (label != "volatile").then_some(())?;
        Some((label.to_owned(), have.as_str()?.to_owned()))
    };
    let want = &step["response"]["body"];
    [
        at(&want["_id"], &got["_id"]),
        at(&want["alerts"][0]["id"], &got["alerts"][0]["id"]),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Every difference between the recording and this node, by step.
pub(crate) fn differences() -> Vec<String> {
    replay("alerting.json", replayed, rig(), &[])
}

/// Every difference between the recording `file` and this node, over the
/// steps `replayed` keeps, after creating the `indices`.
pub(crate) fn replay(
    file: &str,
    replayed: fn(usize) -> bool,
    r: Rig,
    indices: &[&str],
) -> Vec<String> {
    replay_with(file, replayed, r, indices, None)
}

/// A `_bulk` step of a recording: its index and its body, handed to the
/// test's own store instead of being sent.
pub(crate) type OnBulk<'a> = &'a dyn Fn(&str, &str);

/// As [`replay`], with the steps that carry a raw body (documents added to
/// an index) handed to `on_bulk`.
pub(crate) fn replay_with(
    file: &str,
    replayed: fn(usize) -> bool,
    r: Rig,
    indices: &[&str],
    on_bulk: Option<OnBulk<'_>>,
) -> Vec<String> {
    let _switch = crate::support::PAINLESS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    for index in indices {
        let (status, _) = send(
            r.server.local_addr(),
            "PUT",
            &format!("/{index}"),
            None,
            None,
        );
        assert_eq!(status, 200);
    }
    let recording = fixture(file);
    let mut labels: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    let fill = |text: &str, labels: &HashMap<String, String>| {
        labels.iter().fold(text.to_owned(), |t, (k, v)| {
            t.replace(&format!("{{{k}}}"), v)
        })
    };
    for (i, step) in recording["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .enumerate()
    {
        if !replayed(i) {
            continue;
        }
        let req = &step["request"];
        if let (Some(on_bulk), Some(raw)) = (on_bulk, req["raw"].as_str()) {
            let index = req["path"].as_str().and_then(|p| p.split('/').nth(1));
            on_bulk(index.expect("an index path"), raw);
            continue;
        }
        let method = req["method"].as_str().expect("method");
        let mut target = fill(req["path"].as_str().expect("path"), &labels);
        if let Some(q) = req["query"].as_object() {
            let pairs: Vec<String> = q
                .iter()
                .map(|(k, v)| format!("{k}={}", fill(v.as_str().unwrap_or_default(), &labels)))
                .collect();
            target = format!("{target}?{}", pairs.join("&"));
        }
        let body = req.get("body").map(|b| fill(&b.to_string(), &labels));
        let (status, got) = send(
            r.server.local_addr(),
            method,
            &target,
            None,
            body.as_deref(),
        );
        let name = step["name"].as_str().unwrap_or_default();
        let want = &step["response"];
        let want_status = want["status"].as_u64().unwrap_or(0);
        if u64::from(status) != want_status {
            out.push(format!(
                "step {i} [{name}]: status wanted {want_status}, got {status}"
            ));
        }
        if method != "HEAD" {
            let mut d = Vec::new();
            diff(&want["body"], &got, "", &labels, &mut d);
            out.extend(d.into_iter().map(|x| format!("step {i} [{name}]: {x}")));
        }
        labels.extend(captured(step, &got));
    }
    oss_reader::painless_switch::set_native_compile(false);
    out
}

/// The steps that still differ, each for a reason the spec lists as a gap:
/// 37 is the plugin's script error text, which carries the position of the
/// failing token in the source.
const GAPS: &[usize] = &[37];

// AC-14
#[test]
fn the_stock_recording_replays_with_only_the_listed_gaps() {
    let found = differences();
    let mut steps: Vec<usize> = found
        .iter()
        .filter_map(|d| d.strip_prefix("step ")?.split(' ').next()?.parse().ok())
        .collect();
    steps.dedup();
    assert_eq!(steps, GAPS, "{}", found.join("\n"));
}
