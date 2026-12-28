//! Script features: a stored Painless score script, run on every document
//! with the query's params, as the stock plugin's `script_feature`.

use crate::ltr::json::record;
use crate::template::{Val, read_val};

/// The most script params a feature's script takes.
const MAX_PARAMS: usize = 256;

/// Reads the stored template as a script object.
fn script_of(template: &str) -> Result<Vec<(String, Val)>, String> {
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let rec = record(template).map_err(|e| e.to_string())?;
    let mut p = rec.parser();
    p.next_token();
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    match read_val(&mut p, 0).map_err(|e| format!("{e:?}"))? {
        Val::Map(entries) => Ok(entries),
        // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
        _ => Err("a script_feature template must be a script object".to_owned()),
    }
}

/// Checks a stored script feature: a Painless `source` that needs nothing
/// this node does not serve.
///
/// # Errors
///
/// The reason the template is refused.
pub fn validate(template: &str) -> Result<(), String> {
    let script = script_of(template)?;
    let get = |key: &str| script.iter().find(|(k, _)| k == key).map(|(_, v)| v);
    match get("lang") {
        None => {}
        Some(Val::Str(lang)) if lang == "painless" => {}
        // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
        Some(_) => return Err("a script_feature runs only lang [painless]".to_owned()),
    }
    if get("id").is_some() {
        return Err(
            // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
            "a script_feature takes an inline [source], not a stored script [id]".to_owned(),
        );
    }
    let source = match get("source").or_else(|| get("code")) {
        Some(Val::Str(s)) => s,
        // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
        _ => return Err("a script_feature needs a [source]".to_owned()),
    };
    if source.contains("feature_vector") || source.contains("extra_logging") {
        return Err(
            "a script_feature reading [feature_vector] or [extra_logging] is not supported by this node yet"
                // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
                .to_owned(),
        );
    }
    if get("params").is_some_and(|p| p.get("term_stat").is_some()) {
        return Err(
            // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
            "a script_feature with [term_stat] is not supported by this node yet".to_owned(),
        );
    }
    Ok(())
}

/// The `function_score` query that runs the feature's script over every
/// document, its params the script's own plus the query params the feature
/// names (renamed by `extra_script_params`).
///
/// # Errors
///
/// A bad template or a param the query lacks.
pub fn query_text(template: &str, wanted: &[String], query_params: &Val) -> Result<String, String> {
    validate(template)?;
    let script = script_of(template)?;
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let mut lang = "painless".to_owned();
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let mut source = String::new();
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let mut params: Vec<(String, Val)> = Vec::new();
    // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
    let mut renames: Vec<(String, String)> = Vec::new();
    for (key, value) in script {
        match (key.as_str(), value) {
            ("lang", Val::Str(s)) => lang = s,
            ("source" | "code", Val::Str(s)) => source = s,
            ("params", Val::Map(entries)) => {
                for (name, value) in entries {
                    if name == "extra_script_params" {
                        if let Val::Map(map) = value {
                            for (from, to) in map {
                                if let Val::Str(to) = to {
                                    renames.push((from, to));
                                }
                            }
                        }
                    } else {
                        Val::put(&mut params, name, value);
                    }
                }
            }
            _ => {}
        }
    }
    for name in wanted {
        let value = query_params
            .get(name)
            // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
            .ok_or_else(|| format!("Missing required param(s): [{name}]"))?
            .clone();
        let target = renames
            .iter()
            .find(|(from, _)| from == name)
            .map_or(name.clone(), |(_, to)| to.clone());
        Val::put(&mut params, target, value);
    }
    if params.len() > MAX_PARAMS {
        // ALLOC: bounded by the stored template, the query params and the feature set, each of which has a limit.
        return Err(format!(
            "a script_feature takes at most {MAX_PARAMS} params"
        ));
    }
    let mut out = String::from(
        r#"{"function_score":{"query":{"match_all":{}},"boost_mode":"replace","script_score":{"script":{"lang":"#,
    );
    Val::Str(lang).write_json(&mut out);
    out.push_str(r#","source":"#);
    Val::Str(source).write_json(&mut out);
    out.push_str(r#","params":"#);
    Val::Map(params).write_json(&mut out);
    out.push_str("}}}}");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{query_text, validate};
    use crate::template::Val;

    const SCRIPT: &str = r#"{"lang":"painless","source":"params.w + params.k","params":{"k":1,"extra_script_params":{"q":"w"}}}"#;

    #[test]
    fn query_params_join_the_script_params_under_their_renames() {
        let params = Val::Map(vec![("q".to_owned(), Val::Int(3))]);
        let text = query_text(SCRIPT, &["q".to_owned()], &params).expect("builds");
        assert!(text.contains(r#""source":"params.w + params.k""#), "{text}");
        assert!(text.contains(r#""params":{"k":1,"w":3}"#), "{text}");
        assert!(query_text(SCRIPT, &["q".to_owned()], &Val::Map(Vec::new())).is_err());
    }

    #[test]
    fn what_this_node_cannot_run_is_refused() {
        assert!(validate(SCRIPT).is_ok());
        for bad in [
            r#"{"lang":"expression","source":"1"}"#,
            r#"{"id":"stored"}"#,
            r#"{"source":"params.feature_vector.get(0)"}"#,
            r#"{"source":"1","params":{"term_stat":{}}}"#,
            r#"{"lang":"painless"}"#,
            "[1]",
            "{",
        ] {
            assert!(validate(bad).is_err(), "{bad}");
        }
    }
}
