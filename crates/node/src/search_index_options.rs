//! Shared REST index options for Count and field capabilities.

use oss_rest::{Exception, Request, RestError};

/// IndicesOptions reads booleans from the REST parameter map.
pub(super) fn flag(
    req: &Request<'_>,
    name: &'static str,
    default: bool,
) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(value) if value.chars().all(java_whitespace) => Ok(default),
        Some(value) => {
            const KIND: &str = "illegal_argument_exception";
            // ALLOC: two bounded messages and the cause box on a validation failure.
            let cause = Exception::new(
                KIND,
                format!("Failed to parse value [{value}] as only [true] or [false] are allowed."),
            );
            let error = Exception::new(KIND, format!("Could not convert [{name}] to boolean"))
                .with_own_root()
                .caused_by(cause);
            Err(RestError::exception(400, error))
        }
    }
}

/// Blank values in stock index options use Java's whitespace rules.
pub(super) fn java_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | '\u{1c}'..='\u{1f}' | ' ' | '\u{1680}'
            | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}'
    )
}

/// Validate the options and report whether open and hidden indices match.
pub(super) fn expansion(value: Option<&str>) -> Result<(bool, bool), RestError> {
    let mut open = false;
    let mut hidden = false;
    let options = value.unwrap_or("open").trim_end_matches(',');
    if options.is_empty() {
        return Ok((false, false));
    }
    for item in options.split(',') {
        match item {
            "all" => (open, hidden) = (true, true),
            "none" => (open, hidden) = (false, false),
            "open" => open = true,
            "hidden" => hidden = true,
            "closed" => {}
            text => {
                return Err(RestError::illegal_argument(format!(
                    "No valid expand wildcard value [{text}]"
                )));
            }
        }
    }
    Ok((open, hidden))
}
