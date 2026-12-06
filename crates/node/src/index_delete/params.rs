//! Validates the stock acknowledgement and index options before deletion.

use oss_rest::{Exception, Request, RestError};

/// The accepted operation parameters of both index delete paths.
pub(super) const NAMES: &[&str] = &[
    "index",
    "timeout",
    "cluster_manager_timeout",
    "master_timeout",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
    "ignore_throttled",
];

pub(super) enum MissingIndex {
    Concrete,
    RequiredExpression,
    Ignored,
}

pub(super) fn check(req: &Request<'_>) -> Result<MissingIndex, RestError> {
    let preferred = req.param("cluster_manager_timeout");
    if let Some(value) = req.param("timeout") {
        timeout("timeout", &value)?;
    }
    if let Some(value) = &preferred {
        timeout("cluster_manager_timeout", value)?;
    }
    if let Some(value) = req.param("master_timeout") {
        if preferred.is_some() {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "parse_exception",
                    "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
                ),
            ));
        }
        timeout("master_timeout", &value)?;
    }
    if let Some(value) = req.param("expand_wildcards")
        && let Some(invalid) = invalid_wildcard(&value)
    {
        // ALLOC: one error naming the bounded invalid option.
        return Err(RestError::illegal_argument(format!(
            "No valid expand wildcard value [{invalid}]"
        )));
    }
    let ignore = boolean(req, "ignore_unavailable", false)?;
    let allow = boolean(req, "allow_no_indices", true)?;
    boolean(req, "ignore_throttled", false)?;
    Ok(match (ignore, allow) {
        (false, _) => MissingIndex::Concrete,
        (true, false) => MissingIndex::RequiredExpression,
        (true, true) => MissingIndex::Ignored,
    })
}

fn invalid_wildcard(value: &str) -> Option<&str> {
    let options = value.trim_end_matches(',');
    if options.is_empty() {
        return None;
    }
    options
        .split(',')
        .find(|part| !matches!(*part, "open" | "closed" | "hidden" | "none" | "all"))
}

fn boolean(req: &Request<'_>, name: &str, default: bool) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None => Ok(default),
        Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(value) if value.chars().all(java_whitespace) => Ok(default),
        Some(value) => {
            const KIND: &str = "illegal_argument_exception";
            // ALLOC: two bounded messages and the nested error.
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

/// The whitespace recognized by Java's String.isBlank.
fn java_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r'
            | '\u{1c}'..='\u{1f}'
            | ' '
            | '\u{1680}'
            | '\u{2000}'..='\u{2006}'
            | '\u{2008}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}'
    )
}

/// These durations are syntactic options. The acknowledged write is fenced by
/// object storage, and neither timeout selects a separate manager or copy count.
fn timeout(name: &str, value: &str) -> Result<(), RestError> {
    let invalid = |why: &str| {
        // ALLOC: one bounded setting and its value in the error.
        RestError::illegal_argument(format!(
            "failed to parse setting [{name}] with value [{value}] as a time value: {why}"
        ))
    };
    let trim = |c| c <= '\u{20}';
    let text = value.trim_matches(trim);
    let units = ["nanos", "micros", "ms", "s", "m", "h", "d"];
    let parts = units.iter().find_map(|unit| {
        let offset = text.len().checked_sub(unit.len())?;
        let (digits, suffix) = text.split_at_checked(offset)?;
        (suffix.eq_ignore_ascii_case(unit) && (*unit != "m" || value.ends_with('m')))
            .then_some(digits.trim_matches(trim))
    });
    let Some(digits) = parts else {
        if (!text.is_empty() && text.bytes().all(|byte| byte == b'0'))
            || text
                .strip_prefix('-')
                .is_some_and(|tail| tail.trim_start_matches('0') == "1")
        {
            return Ok(());
        }
        return Err(invalid("unit is missing or unrecognized"));
    };
    match digits.parse::<i64>() {
        Ok(number) if number >= -1 => Ok(()),
        Ok(_) => Err(invalid("negative durations are not supported")),
        Err(_) => {
            // ALLOC: one bounded input in the top-level error and one in the cause.
            let normalized = digits.to_ascii_lowercase();
            let fraction =
                digits.as_bytes().first().is_some_and(|first| {
                    first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.')
                }) && digits.parse::<f64>().is_ok();
            let reason = if fraction {
                format!("failed to parse [{value}], fractional time values are not supported")
            } else {
                format!("failed to parse [{value}]")
            };
            let cause = Exception::new(
                "number_format_exception",
                format!("For input string: \"{normalized}\""),
            )
            .plain();
            Err(RestError::exception(
                400,
                Exception::new("illegal_argument_exception", reason).caused_by(cause),
            ))
        }
    }
}
