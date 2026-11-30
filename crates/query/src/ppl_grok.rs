//! The PPL `grok` command: a grok pattern, `%{WORD:name}` pieces among plain regex, is
//! rewritten to the named-group regex `parse` runs.

use crate::Error;

/// The built-in grok names this port knows, each as the regex it stands for.
fn builtin(name: &str) -> Option<&'static str> {
    Some(match name {
        "WORD" => r"\b\w+\b",
        "INT" => r"[+-]?\d+",
        "NUMBER" => r"[+-]?(?:\d+(?:\.\d+)?|\.\d+)",
        "NOTSPACE" => r"\S+",
        "SPACE" => r"\s*",
        "DATA" => r".*?",
        "GREEDYDATA" => r".*",
        "USERNAME" | "USER" => r"[a-zA-Z0-9._-]+",
        "IPV4" => r"\d{1,3}(?:\.\d{1,3}){3}",
        _ => return None,
    })
}

/// The regex a grok pattern stands for; a name that is not built in, or a `%{` that is
/// never closed, is a 400.
pub(crate) fn translate(pattern: &str) -> Result<String, Error> {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(at) = rest.find("%{") {
        out.push_str(&rest[..at]);
        let body = &rest[at.saturating_add(2)..];
        let Some(end) = body.find('}') else {
            return Err(Error::unsupported("a grok pattern with an unclosed %{"));
        };
        let (name, alias) = match body[..end].split_once(':') {
            Some((n, a)) => (n, Some(a)),
            None => (&body[..end], None),
        };
        let Some(regex) = builtin(name) else {
            return Err(Error::unsupported(
                "this grok pattern name is not supported",
            ));
        };
        match alias {
            Some(a) => out.push_str(&format!("(?<{a}>{regex})")),
            None => out.push_str(&format!("(?:{regex})")),
        }
        rest = &body[end.saturating_add(1)..];
    }
    out.push_str(rest);
    Ok(out)
}
