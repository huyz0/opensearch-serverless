//! The components whose parameters are not a plain table row: lists written
//! as inline resources and the stemmer's language names.

use lucene_analysis::factory::JavaArgs;

use super::table::Resources;
use super::{AnalysisError, Params};

pub(super) fn only_type(
    params: &Params,
    name: &str,
    allowed: &[&str],
    label: &str,
) -> Result<(), AnalysisError> {
    for key in params.keys() {
        if key != "type" && !allowed.contains(&key.as_str()) {
            return Err(AnalysisError::new(format!(
                "{label} [{name}]: parameter [{key}] is not supported by this node yet"
            )));
        }
    }
    Ok(())
}

/// `stop`: `stopwords` (`_english_`, `_none_` or a list), `ignore_case`.
pub(super) fn stop(
    params: &Params,
    name: &str,
    resources: &mut Resources,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["stopwords", "ignore_case"], "token filter")?;
    let mut args = JavaArgs::new();
    if let Some(case) = params.get("ignore_case") {
        args.put("ignoreCase", &case.join(","));
    }
    let words = params.get("stopwords").map(Vec::as_slice);
    match words {
        None | Some([]) => {}
        Some([one]) if one == "_english_" => {}
        Some([one]) if one == "_none_" => {
            args.put("words", &resources.add(String::new()));
            args.put("format", "wordset");
        }
        Some(list) => {
            if list.iter().any(|w| w.starts_with('_') && w.ends_with('_')) {
                return Err(AnalysisError::new(format!(
                    "token filter [{name}]: the named stop word lists other than _english_ and _none_ are not supported by this node yet"
                )));
            }
            let text = list.join("\n");
            args.put("words", &resources.add(text));
            args.put("format", "wordset");
        }
    }
    Ok(("stop", args))
}

/// `mapping`: `mappings` as `a => b` entries, written as Lucene's file.
pub(super) fn mapping(
    params: &Params,
    name: &str,
    resources: &mut Resources,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["mappings"], "char filter")?;
    let mut text = String::new();
    for entry in params.get("mappings").into_iter().flatten() {
        if entry.contains('\\') {
            return Err(AnalysisError::new(format!(
                "char filter [{name}]: mapping [{entry}] has a backslash, which this node does not read yet"
            )));
        }
        let (from, to) = entry.rsplit_once("=>").ok_or_else(|| {
            AnalysisError::new(format!(
                "char filter [{name}]: mapping [{entry}] is not of the form `a => b`"
            ))
        })?;
        let quote = |s: &str| s.trim().replace('\\', "\\\\").replace('"', "\\\"");
        text.push_str(&format!("\"{}\" => \"{}\"\n", quote(from), quote(to)));
    }
    let mut args = JavaArgs::new();
    args.put("mapping", &resources.add(text));
    Ok(("mapping", args))
}

/// `stemmer`: the English stemmers by their OpenSearch `language`; the
/// other languages are not built yet.
pub(super) fn stemmer(
    params: &Params,
    name: &str,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["language", "name"], "token filter")?;
    let language = params
        .get("language")
        .or_else(|| params.get("name"))
        .and_then(|v| v.first())
        .map_or("porter".to_owned(), |l| l.to_ascii_lowercase());
    let mut args = JavaArgs::new();
    let spi = match language.as_str() {
        "english" | "porter" => "porterStem",
        "light_english" | "kstem" => "kStem",
        "minimal_english" => "englishMinimalStem",
        "porter2" => {
            args.put("language", "English");
            "snowballPorter"
        }
        other => {
            return Err(AnalysisError::new(format!(
                "token filter [{name}]: stemmer language [{other}] is not supported by this node yet"
            )));
        }
    };
    Ok((spi, args))
}
