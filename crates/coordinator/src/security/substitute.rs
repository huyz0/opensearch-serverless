//! The substitution of a role's document-level security query: `${user.name}`,
//! `${user.roles}` and `${attr.<kind>.<name>}` replaced by what the request's user is.

use oss_doc::mapping::json::parse;

use super::authz::MAX_FILTER_BYTES;

/// A JSON string's content: `text` with what a string cannot hold escaped.
fn escaped(text: &str) -> String {
    // ALLOC: one substituted value, at most twice its length.
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            // ALLOC: one control character's escape, six bytes.
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

/// `template` with `${user.name}`, `${user.roles}` and `${attr.*}` replaced, each value
/// escaped so it cannot leave its string. `${user.name}` and `${attr.*}` (an
/// attribute the user does not have refuses the query) are taken only inside
/// a JSON string, and `${user.roles}` (a comma-separated list of quoted
/// strings) only outside one, so no value can restructure the query. `None`
/// for any other variable, an unclosed one, a variable in the wrong place, a
/// template or result over [`MAX_FILTER_BYTES`] (checked as it grows), or a
/// result that is not JSON.
pub(super) fn substitute(
    template: &str,
    name: &str,
    backend_roles: &[String],
    attribute: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if template.len() > MAX_FILTER_BYTES {
        return None;
    }
    // ALLOC: one request's filter, at most MAX_FILTER_BYTES.
    let mut out = String::with_capacity(template.len());
    let mut in_string = false;
    let mut escaped_next = false;
    let mut chars = template.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '$' && template[at..].starts_with("${") {
            let end = template[at..].find('}')?;
            let variable = template.get(at.checked_add(2)?..at.checked_add(end)?)?;
            match (variable, in_string) {
                ("user.name", true) => out.push_str(&escaped(name)),
                ("user.roles", false) => {
                    for (i, role) in backend_roles.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push('"');
                        out.push_str(&escaped(role));
                        out.push('"');
                        if out.len() > MAX_FILTER_BYTES {
                            return None;
                        }
                    }
                }
                (var, true) if var.starts_with("attr.") => {
                    out.push_str(&escaped(&attribute(var)?));
                }
                _ => return None,
            }
            // Skip the variable's text.
            let stop = at.checked_add(end)?;
            while chars.peek().is_some_and(|(i, _)| *i <= stop) {
                chars.next();
            }
        } else {
            if in_string {
                if escaped_next {
                    escaped_next = false;
                } else if c == '\\' {
                    escaped_next = true;
                } else if c == '"' {
                    in_string = false;
                }
            } else if c == '"' {
                in_string = true;
            }
            out.push(c);
        }
        if out.len() > MAX_FILTER_BYTES {
            return None;
        }
    }
    parse(out.as_bytes()).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(name: &str) -> Option<String> {
        match name {
            "attr.proxy.dept" => Some("a\"b".to_owned()),
            _ => None,
        }
    }

    #[test]
    fn an_attribute_is_escaped_into_a_string_and_a_missing_one_refuses() {
        let t = r#"{"term":{"d":"${attr.proxy.dept}"}}"#;
        assert_eq!(
            substitute(t, "u", &[], &attr).as_deref(),
            Some(r#"{"term":{"d":"a\"b"}}"#)
        );
        let missing = r#"{"term":{"d":"${attr.proxy.none}"}}"#;
        assert_eq!(substitute(missing, "u", &[], &attr), None);
    }

    #[test]
    fn an_attribute_outside_a_string_refuses() {
        let t = r#"{"terms":{"d":[${attr.proxy.dept}]}}"#;
        assert_eq!(substitute(t, "u", &[], &attr), None);
    }
}
