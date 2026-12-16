//! `${VAR}` and `${VAR:default}` placeholders, as stock's settings builder replaces them.

/// `value` with each placeholder replaced from `env`.
///
/// A default may itself hold a placeholder, and an empty default (`${VAR:}`) is
/// a value. A name `env` does not answer and that has no default refuses.
///
/// # Errors
///
/// The unresolved name, or an opening `${` with no closing `}`.
pub fn replace(value: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    nested(value, env, 0)
}

/// The deepest a default may hold placeholders in placeholders.
const MAX_NESTING: usize = 16;

fn nested(
    value: &str,
    env: &dyn Fn(&str) -> Option<String>,
    depth: usize,
) -> Result<String, String> {
    if depth > MAX_NESTING {
        return Err(format!(
            "placeholders nest deeper than {MAX_NESTING} levels"
        ));
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((before, after)) = rest.split_once("${") {
        out.push_str(before);
        let end = closing(after)
            .ok_or_else(|| "a placeholder opened by [${] is not closed".to_owned())?;
        let (body, tail) = after.split_at(end);
        let (name, default) = match body.split_once(':') {
            Some((name, default)) => (name, Some(default)),
            None => (body, None),
        };
        match env(name) {
            Some(found) => out.push_str(&found),
            None => match default {
                Some(default) => out.push_str(&nested(default, env, depth.saturating_add(1))?),
                None => return Err(format!("could not resolve placeholder '{name}'")),
            },
        }
        rest = tail.strip_prefix('}').unwrap_or(tail);
    }
    out.push_str(rest);
    Ok(out)
}

/// The offset of the `}` that closes a placeholder whose body starts `inner`,
/// skipping the braces of placeholders nested in its default.
fn closing(inner: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut chars = inner.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '$' if chars.peek().is_some_and(|&(_, next)| next == '{') => {
                chars.next();
                depth = depth.saturating_add(1);
            }
            '}' if depth == 0 => return Some(at),
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name {
            "A" => Some("alpha".to_owned()),
            "B" => Some("${A}".to_owned()),
            _ => None,
        }
    }

    #[test]
    fn a_placeholder_is_replaced_and_text_around_it_is_kept() {
        assert_eq!(replace("x-${A}-y", &env).unwrap(), "x-alpha-y");
        assert_eq!(replace("plain", &env).unwrap(), "plain");
        assert_eq!(replace("${A}${A}", &env).unwrap(), "alphaalpha");
    }

    #[test]
    fn a_default_answers_only_an_unset_name() {
        assert_eq!(replace("${A:zzz}", &env).unwrap(), "alpha");
        assert_eq!(replace("${NOPE:zzz}", &env).unwrap(), "zzz");
        assert_eq!(replace("a${NOPE:}b", &env).unwrap(), "ab");
    }

    #[test]
    fn a_default_may_hold_a_placeholder() {
        assert_eq!(replace("${NOPE:${A}}", &env).unwrap(), "alpha");
        assert_eq!(replace("${NOPE:x:y}", &env).unwrap(), "x:y");
    }

    #[test]
    fn a_replaced_value_is_not_replaced_again() {
        assert_eq!(replace("${B}", &env).unwrap(), "${A}");
    }

    #[test]
    fn an_unresolved_name_is_refused_naming_it_and_no_value() {
        let err = replace("${NOPE}", &env).unwrap_err();
        assert!(err.contains("NOPE"), "{err}");
        let err = replace("pw-s3cret${A", &env).unwrap_err();
        assert!(!err.contains("s3cret"), "{err}");
    }

    #[test]
    fn placeholders_nested_without_end_are_refused_not_followed() {
        let deep = format!("{}x{}", "${N:".repeat(10_000), "}".repeat(10_000));
        assert!(replace(&deep, &env).is_err());
    }
}
