//! Selects the concrete targets of a deployment-wide Count request.

use std::time::Instant;

use oss_blob::BlobStore;
use oss_reader::dsl::SearchSource;
use oss_rest::{Exception, Meta, Request, RestError};

use super::super::alias::GLOBAL_COUNT_CANDIDATES;
use super::{Answer, NO_COUNT, NO_COUNT_WITH_CUTOFF, SearchService};

pub(super) struct GlobalOptions {
    open: bool,
    hidden: bool,
    allow_none: bool,
}

impl GlobalOptions {
    pub(super) fn of(req: &Request<'_>) -> Result<Self, Answer> {
        let (open, hidden) =
            expansion(req.param("expand_wildcards").as_deref()).map_err(Answer::Rest)?;
        count_flag(req, "ignore_unavailable", false)?;
        let allow_none = count_flag(req, "allow_no_indices", true)?;
        count_flag(req, "ignore_throttled", false)?;
        let _route = super::uri_query::route::Asked::of(req).map_err(Answer::Rest)?;
        Ok(Self {
            open,
            hidden,
            allow_none,
        })
    }
}

/// Global Count decodes these options from its REST parameter map.
fn count_flag(req: &Request<'_>, name: &'static str, default: bool) -> Result<bool, Answer> {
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
            Err(Answer::Rest(RestError::exception(400, error)))
        }
    }
}

/// Blank values in stock index options use Java's whitespace rules.
fn java_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | '\u{1c}'..='\u{1f}' | ' ' | '\u{1680}'
            | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}'
    )
}

impl<S: BlobStore + 'static> SearchService<S> {
    pub(super) fn count_global(
        &self,
        req: &mut Request<'_>,
        source: &SearchSource,
        options: GlobalOptions,
        started: Instant,
    ) -> Result<Vec<u8>, Answer> {
        if !options.open {
            return empty(options.allow_none, source.terminate_after != 0);
        }
        let catalog = self
            .aliases
            .get()
            .ok_or_else(|| RestError::illegal_argument("this node has no deployment index catalog"))
            .map_err(Answer::Rest)?;
        let body = req.body();
        // The raw and retained names survive until the count is dispatched.
        body.reserve(GLOBAL_COUNT_CANDIDATES * (4 << 10))
            .map_err(Answer::Rest)?;
        let indexes = catalog
            .deployment_indexes(options.hidden, &body.budget())
            .map_err(Answer::Rest)?;
        if indexes.is_empty() {
            return empty(options.allow_none, source.terminate_after != 0);
        }
        self.count_many(req, &indexes, source, started)
    }
}

fn expansion(value: Option<&str>) -> Result<(bool, bool), RestError> {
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

fn empty(allowed: bool, has_cutoff: bool) -> Result<Vec<u8>, Answer> {
    if allowed {
        // ALLOC: the short stock empty count body.
        let answer = if has_cutoff {
            NO_COUNT_WITH_CUTOFF
        } else {
            NO_COUNT
        };
        return Ok(answer.to_vec());
    }
    Err(Answer::Rest(RestError::exception(
        404,
        Exception::new(
            "index_not_found_exception",
            "no such index [_all] and no indices exist",
        )
        .with_meta("index", Meta::Str("_all".to_owned()))
        .with_meta("resource.id", Meta::Str("_all".to_owned()))
        .with_meta("resource.type", Meta::Str("index_expression".to_owned()))
        .with_meta("index_uuid", Meta::Str("_na_".to_owned())),
    )))
}
