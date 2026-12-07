//! The built-in pattern catalog exposed by OpenSearch's Grok discovery action.

use std::io::Write as _;

use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};

// Apache-2.0 pattern bank from OpenSearch 3.10.0, libs/grok/src/main/resources/patterns.
// One encoded JSON member per line, in the unsorted release response order.
const BANK: &str = include_str!("grok_patterns.jsonl");
const PATTERNS: usize = 312;
const OPEN: &[u8] = br#"{"patterns":{"#;
const CLOSE: &[u8] = b"}}";

pub(super) fn routes(router: Router) -> Result<Router, RouteError> {
    router.route_with_deferred_query_params(Method::Get, "/_ingest/processor/grok", &["s"], serve)
}

fn serve(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let sorted = match req.param("s").as_deref() {
        None | Some("false") => false,
        Some("" | "true") => true,
        Some(value) if value.chars().all(java_whitespace) => false,
        // ALLOC: one diagnostic containing the bounded sort option.
        Some(value) => {
            return Err(RestError::illegal_argument(format!(
                "Failed to parse value [{value}] as only [true] or [false] are allowed."
            )));
        }
    };
    req.check_query_params(&[])?;
    let entries = if sorted {
        // ALLOC: one borrowed reference per built-in pattern in the catalog.
        req.body()
            .reserve(PATTERNS.saturating_mul(size_of::<&str>()))?;
        let mut entries = Vec::with_capacity(PATTERNS);
        entries.extend(BANK.lines());
        entries.sort_unstable();
        entries
    } else {
        Vec::new()
    };
    // Commas take the place of newlines between members, and the final newline is dropped.
    let bytes = BANK
        .len()
        .saturating_sub(1)
        .saturating_add(OPEN.len())
        .saturating_add(CLOSE.len());
    let mut output = resp.start(
        200,
        Some(JSON),
        Length::Known(u64::try_from(bytes).unwrap_or(u64::MAX)),
        &[],
    )?;
    output.write_all(OPEN)?;
    if sorted {
        write_members(&mut output, entries.into_iter())?;
    } else {
        write_members(&mut output, BANK.lines())?;
    }
    output.write_all(CLOSE)?;
    output.finish()
}

fn write_members<'a>(
    output: &mut impl std::io::Write,
    members: impl Iterator<Item = &'a str>,
) -> std::io::Result<()> {
    for (index, member) in members.enumerate() {
        if index > 0 {
            output.write_all(b",")?;
        }
        output.write_all(member.as_bytes())?;
    }
    Ok(())
}

fn java_whitespace(c: char) -> bool {
    matches!(c, '\u{1c}'..='\u{1f}')
        || (c.is_whitespace() && !matches!(c, '\u{85}' | '\u{a0}' | '\u{2007}' | '\u{202f}'))
}
