//! The comparison the stock-recording replays share: `<volatile>` and `<label>`
//! match anything, `<n>` inside a text matches digits.

use serde_json::Value;

/// `<volatile>` and `<label>` match anything; `<n>` inside a text matches digits.
pub(crate) fn text_matches(want: &str, got: &str) -> bool {
    if want.starts_with('<') && want.ends_with('>') && !want.contains(' ') {
        return true;
    }
    let mut rest = got;
    let mut parts = want.split("<n>").peekable();
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(after) = rest.strip_prefix(first) else {
        return false;
    };
    rest = after;
    while let Some(part) = parts.next() {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        let Some(after) = rest.strip_prefix(part) else {
            return false;
        };
        rest = after;
        if parts.peek().is_none() {
            return rest.is_empty();
        }
    }
    rest.is_empty()
}

pub(crate) fn diff(want: &Value, got: &Value, path: &str, out: &mut Vec<String>) {
    match (want, got) {
        (Value::String(w), Value::String(g)) if text_matches(w, g) => {}
        (Value::String(w), _) if w.starts_with('<') && w.ends_with('>') && !w.contains(' ') => {
            if got.is_null() && w == "<volatile>" {
                out.push(format!("{path}: wanted a value, got null"));
            }
        }
        (Value::Object(w), Value::Object(g)) => {
            for (k, v) in w {
                match g.get(k) {
                    Some(x) => diff(v, x, &format!("{path}.{k}"), out),
                    None => out.push(format!("{path}.{k}: missing")),
                }
            }
            for k in g.keys().filter(|k| !w.contains_key(*k)) {
                out.push(format!("{path}.{k}: extra"));
            }
        }
        (Value::Array(w), Value::Array(g)) if w.len() == g.len() => {
            for (i, (a, b)) in w.iter().zip(g).enumerate() {
                diff(a, b, &format!("{path}[{i}]"), out);
            }
        }
        _ if want == got => {}
        _ => out.push(format!("{path}: wanted {want}, got {got}")),
    }
}

pub(crate) fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/stock-plugins/ism.json"
    );
    let file = std::fs::File::open(path).expect("fixture");
    serde_json::from_reader(std::io::BufReader::new(file)).expect("json")
}
