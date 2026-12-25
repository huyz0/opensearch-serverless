//! `opensearch.yml` as flat dotted keys: nested maps and flat keys alike.

use saphyr::Yaml;

/// The largest settings file read.
pub const MAX_BYTES: usize = 1 << 20;

/// The settings `text` holds, each key as its dotted path.
///
/// A scalar keeps the text it was written with; a list of scalars becomes one
/// comma-joined value (the items of a list of DNs, [`super::list::ESCAPED`], escaped so
/// [`super::list::items`] gives them back whole); a null is not a setting. Anchors, aliases, more than one
/// document, a key named twice (also once nested and once flat) and a value
/// that is a list of lists or maps are refused.
///
/// # Errors
///
/// What the file holds that is refused, naming `file`.
pub fn flatten(text: &str, file: &str) -> Result<Vec<(String, String)>, String> {
    use saphyr::YamlLoader;
    use saphyr_parser::Parser;
    let refuse = |why: String| format!("{file}: {why}");
    if text.len() > MAX_BYTES {
        return Err(refuse(format!("more than {MAX_BYTES} bytes")));
    }
    too_deep(text).map_err(refuse)?;
    let mut loader = YamlLoader::<Yaml>::default();
    loader.early_parse(false);
    loader.alias_limit(0);
    let mut parser = Parser::new_from_str(text);
    parser
        .load(&mut loader, true)
        .map_err(|e| refuse(e.to_string()))?;
    if let Some(e) = loader.error() {
        return Err(refuse(e.to_string()));
    }
    let docs = loader.into_documents();
    let mut out = Vec::new();
    match docs.as_slice() {
        [] => {}
        [Yaml::Mapping(map)] => walk(map, "", 0, &mut out).map_err(refuse)?,
        [Yaml::Value(_) | Yaml::Representation(..)] if text.trim().is_empty() => {}
        [_] => return Err(refuse("the top level must be a map of settings".to_owned())),
        _ => return Err(refuse("more than one YAML document".to_owned())),
    }
    let mut keys: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort_unstable();
    for pair in keys.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a == b {
            return Err(refuse(format!("duplicate setting [{a}]")));
        }
        if b.len() > a.len() && b.starts_with(a) && b.as_bytes().get(a.len()) == Some(&b'.') {
            return Err(refuse(format!(
                "[{a}] is both a value and a group of settings"
            )));
        }
    }
    Ok(out)
}

/// The deepest flow nesting (`[`, `{`) the file may have, and the widest indent in columns:
/// the parser and the loader recurse on both, so the bound is checked before they run.
const MAX_FLOW: usize = 32;
const MAX_INDENT: usize = 128;

fn too_deep(text: &str) -> Result<(), String> {
    let mut flow = 0usize;
    for line in text.lines() {
        let indent = line.len().saturating_sub(line.trim_start().len());
        if indent > MAX_INDENT {
            return Err(format!("a line is indented more than {MAX_INDENT} columns"));
        }
        for c in line.chars() {
            match c {
                '[' | '{' => {
                    flow = flow.saturating_add(1);
                    if flow > MAX_FLOW {
                        return Err(format!("brackets nest deeper than {MAX_FLOW} levels"));
                    }
                }
                ']' | '}' => flow = flow.saturating_sub(1),
                _ => {}
            }
        }
    }
    Ok(())
}

const MAX_DEPTH: usize = 32;

fn walk(
    map: &saphyr::Mapping<'_>,
    prefix: &str,
    depth: usize,
    out: &mut Vec<(String, String)>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("settings nest deeper than {MAX_DEPTH} levels"));
    }
    for (key, value) in map {
        let name = text_of(key).ok_or_else(|| format!("a key under [{prefix}] is not text"))?;
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}.{name}")
        };
        match value {
            Yaml::Mapping(inner) => walk(inner, &path, depth.saturating_add(1), out)?,
            Yaml::Sequence(items) => {
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    let text = text_of(item).ok_or_else(|| {
                        format!("[{path}] is a list of something other than plain values")
                    })?;
                    parts.push(if super::list::ESCAPED.contains(&path.as_str()) {
                        super::list::escaped(&text)
                    } else {
                        text
                    });
                }
                out.push((path, parts.join(",")));
            }
            Yaml::Alias(_) | Yaml::BadValue => {
                return Err(format!("[{path}] is an alias or not a valid value"));
            }
            scalar => {
                if let Some(text) = text_of(scalar)
                    && !is_null(scalar)
                {
                    out.push((path, text));
                }
            }
        }
    }
    Ok(())
}

/// A scalar's text as written; `None` for a map, list or alias.
fn text_of(node: &Yaml<'_>) -> Option<String> {
    match node {
        Yaml::Representation(text, _, _) => Some(text.to_string()),
        Yaml::Value(saphyr::Scalar::String(text)) => Some(text.to_string()),
        _ => None,
    }
}

/// Whether a scalar is YAML's null: empty, `~` or `null`, written plain.
fn is_null(node: &Yaml<'_>) -> bool {
    match node {
        Yaml::Representation(text, style, _) => {
            *style == saphyr::ScalarStyle::Plain
                && matches!(text.as_ref(), "" | "~" | "null" | "Null" | "NULL")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(text: &str) -> Vec<(String, String)> {
        let mut got = flatten(text, "f").expect("valid");
        got.sort();
        got
    }

    fn pair(k: &str, v: &str) -> (String, String) {
        (k.to_owned(), v.to_owned())
    }

    #[test]
    fn nested_and_flat_keys_give_the_same_settings() {
        let nested = flat("serverless:\n  node:\n    fs_root: /data\ncluster:\n  name: c\n");
        let dotted = flat("serverless.node.fs_root: /data\ncluster.name: c\n");
        assert_eq!(nested, dotted);
        assert_eq!(
            dotted,
            vec![
                pair("cluster.name", "c"),
                pair("serverless.node.fs_root", "/data")
            ]
        );
    }

    #[test]
    fn a_scalar_keeps_its_text() {
        let got = flat("a.n: 0.50\na.h: 0x10\na.b: true\na.s: \"quoted\"\n");
        assert_eq!(
            got,
            vec![
                pair("a.b", "true"),
                pair("a.h", "0x10"),
                pair("a.n", "0.50"),
                pair("a.s", "quoted")
            ]
        );
    }

    #[test]
    fn a_list_of_scalars_is_one_comma_joined_value() {
        assert_eq!(flat("a.l: [x, y, z]\n"), vec![pair("a.l", "x,y,z")]);
        assert_eq!(
            flat("a:\n  l:\n    - 1\n    - 2\n"),
            vec![pair("a.l", "1,2")]
        );
    }

    #[test]
    fn a_null_is_no_setting() {
        assert!(flat("a.b:\nc.d: ~\ne.f: null\n").is_empty());
    }

    #[test]
    fn an_empty_file_has_no_settings() {
        assert!(flat("").is_empty());
        assert!(flat("# only a comment\n").is_empty());
    }

    #[test]
    fn what_stock_refuses_is_refused() {
        for bad in [
            "a.b: 1\na.b: 2\n",
            "a:\n  b: 1\na.b: 2\n",
            "a: 1\na.b: 2\n",
            "a: &x 1\nb: *x\n",
            "a: 1\n---\nb: 2\n",
            "a: [[1], [2]]\n",
            "a: [{b: 1}]\n",
            "a: [unterminated\n",
            "- just\n- a list\n",
        ] {
            let err = flatten(bad, "opensearch.yml").expect_err(bad);
            assert!(err.contains("opensearch.yml"), "{bad}: {err}");
        }
    }

    #[test]
    fn an_adversarial_file_is_refused_before_it_is_parsed() {
        let brackets = format!("a: {}", "[".repeat(400_000));
        assert!(flatten(&brackets, "f").is_err());
        let braces = format!("{}1{}", "{a:".repeat(300_000), "}".repeat(300_000));
        assert!(flatten(&braces, "f").is_err());
        let indent = format!("a:\n{}b: 1\n", " ".repeat(5_000));
        assert!(flatten(&indent, "f").is_err());
    }

    #[test]
    fn a_wide_flat_file_is_checked_in_linear_time() {
        let mut text = String::new();
        for n in 0..40_000 {
            text.push_str(&format!("serverless.node.k{n}: v\n"));
        }
        assert_eq!(flatten(&text, "f").unwrap().len(), 40_000);
    }

    #[test]
    fn a_file_deeper_than_the_cap_is_refused() {
        let mut text = String::new();
        for depth in 0..40 {
            text.push_str(&"  ".repeat(depth));
            text.push_str(&format!("k{depth}:\n"));
        }
        text.push_str(&"  ".repeat(40));
        text.push_str("v: 1\n");
        assert!(flatten(&text, "f").is_err());
    }
}
