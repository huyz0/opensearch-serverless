//! Stock request flags and errors for index selection.

use oss_rest::{Exception, Meta, Request, RestError};

pub(crate) const PARAMS: &[&str] = &[
    "index",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "ignore_throttled",
];

pub(crate) struct Options {
    pub(super) open: bool,
    pub(super) closed: bool,
    pub(super) hidden: bool,
    pub(super) ignore_missing: bool,
    pub(super) allow_empty: bool,
}

impl Options {
    /// Whether an index that disappears during resolution can be skipped.
    pub(crate) fn ignores_missing(&self) -> bool {
        self.ignore_missing
    }

    pub(crate) fn from_request(req: &Request<'_>) -> Result<Self, RestError> {
        let raw = req.param("expand_wildcards");
        let (mut open, mut closed, mut hidden) = (raw.is_none(), false, false);
        if let Some(raw) = raw.as_deref() {
            let raw = raw.trim_end_matches(',');
            if !raw.is_empty() {
                for item in raw.split(',') {
                    match item {
                        "all" => (open, closed, hidden) = (true, true, true),
                        "none" => (open, closed, hidden) = (false, false, false),
                        "open" => open = true,
                        "hidden" => hidden = true,
                        "closed" => closed = true,
                        bad => {
                            // ALLOC: one error containing the bounded expansion option.
                            return Err(RestError::illegal_argument(format!(
                                "No valid expand wildcard value [{bad}]"
                            )));
                        }
                    }
                }
            }
        }
        let ignore_missing = flag(req, "ignore_unavailable", false)?;
        let allow_empty = flag(req, "allow_no_indices", true)?;
        flag(req, "ignore_throttled", false)?;
        // Resolve the option before constructing any shard work.
        Ok(Self {
            open,
            closed,
            hidden,
            ignore_missing,
            allow_empty,
        })
    }
}

fn flag(req: &Request<'_>, name: &str, default: bool) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(value) if value.chars().all(java_whitespace) => Ok(default),
        Some(value) => {
            // ALLOC: the bounded parse cause and its enclosing exception.
            let cause = Exception::new(
                "illegal_argument_exception",
                format!("Failed to parse value [{value}] as only [true] or [false] are allowed."),
            );
            let reason = Exception::new(
                "illegal_argument_exception",
                format!("Could not convert [{name}] to boolean"),
            )
            .with_own_root()
            .caused_by(cause);
            Err(RestError::exception(400, reason))
        }
    }
}

fn java_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | '\u{1c}'..='\u{1f}' | ' ' | '\u{1680}'
            | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}'
            | '\u{2028}'..='\u{2029}' | '\u{205f}' | '\u{3000}'
    )
}

pub(super) enum Missing {
    Literal,
    Expression,
    Deployment,
}

pub(super) fn missing(name: &str, scope: Missing) -> RestError {
    let (kind, suffix) = match scope {
        Missing::Literal => ("index_or_alias", ""),
        Missing::Expression => ("index_expression", ""),
        Missing::Deployment => ("index_expression", " and no indices exist"),
    };
    // ALLOC: one error with the bounded selector and its stock metadata.
    let error = Exception::new(
        "index_not_found_exception",
        format!("no such index [{name}]{suffix}"),
    )
    .with_meta("index", Meta::Str(name.to_owned()))
    .with_meta("resource.id", Meta::Str(name.to_owned()))
    .with_meta("resource.type", Meta::Str(kind.to_owned()))
    .with_meta("index_uuid", Meta::Str("_na_".to_owned()));
    RestError::exception(404, error)
}
