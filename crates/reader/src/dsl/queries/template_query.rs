//! `template`: a query held as a template whose `"${name}"` placeholders a
//! search pipeline's processors fill from their context variables.
//!
//! Ported from `TemplateQueryBuilder.fromXContent` and `doRewrite`
//! (server/src/main/java/org/opensearch/index/query/TemplateQueryBuilder.java)
//! at OpenSearch 3.10.0. OpenSearch rewrites the template into the query it
//! holds on the coordinator, before any shard sees it; here it is parsed
//! where it is read, as a `wrapper` is, so what comes back is the held query.
//! A template with a `"${name}"` placeholder is refused: Java fills it from
//! a search pipeline's context variables (an `oversample` processor sets
//! `original_size`), or leaves it as written when there are none, and which
//! applies is known only once the pipeline has run.

use crate::dsl::error::DslError;
use crate::dsl::query::{Query, parse_inner};
use crate::dsl::tokens::{Kind, Parser};

/// The start of `doRewrite`'s failure.
const FAILED: &str = "Failed to rewrite template query: ";

/// `TemplateQueryBuilder.fromXContent` then `doRewrite`: the parser is on
/// the template's start, and ends on its end; the query held is returned.
pub fn parse(p: &mut Parser<'_>) -> Result<Query, DslError> {
    let start = p.clone();
    let mut peek = p.clone();
    if peek.next_token() == Some(Kind::EndObject) {
        return Err(DslError::illegal(
            "Template string cannot be empty. A valid template must be provided.",
        ));
    }
    if has_placeholder(start.clone()) {
        return Err(DslError::unsupported(
            "a [template] query with a \"${name}\" placeholder",
        ));
    }
    // `parseInnerQueryBuilder` over the template's object, which must hold
    // one query and end with it.
    match parse_inner(p) {
        Ok(q) => Ok(q),
        // What Java does after the parse (a lookup, a wrapper's source, a
        // breaker) and this node's own refusals are not the rewrite's.
        Err(cause) if !from_the_parse(&cause) => Err(cause),
        Err(cause) => {
            // ALLOC: error path; one message, at most six times the
            // template's recorded text (a control character as `\u00XX`).
            let mut reason = String::from(FAILED);
            compact(start, &mut reason);
            Err(DslError::Failure(
                DslError::illegal(reason)
                    .into_failure()
                    .caused_by(cause.into_failure()),
            ))
        }
    }
}

/// Whether `e` is a failure of parsing the held query, which Java's
/// `doRewrite` catches and wraps.
fn from_the_parse(e: &DslError) -> bool {
    match e {
        DslError::Json(_) => true,
        DslError::TooLarge { .. } => false,
        DslError::Failure(f) => match f.kind {
            "parsing_exception" | "x_content_parse_exception" | "json_parse_exception" => true,
            // A nested template's own rewrite failure is raised in its
            // rewrite, after this one's parse succeeded.
            "illegal_argument_exception" => {
                !f.reason.ends_with("is not supported by this node yet")
                    && !f.reason.starts_with(FAILED)
            }
            _ => false,
        },
    }
}

/// Whether a string or key of the object `p` is on the start of begins
/// with `${`, which `replaceVariables` reads as a placeholder.
fn has_placeholder(mut p: Parser<'_>) -> bool {
    let mut depth = 1usize;
    while let Some(kind) = p.next_token() {
        match kind {
            Kind::StartObject | Kind::StartArray => depth = depth.saturating_add(1),
            Kind::EndObject | Kind::EndArray => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return false;
                }
            }
            Kind::String | Kind::FieldName if p.text().starts_with("${") => return true,
            _ => {}
        }
    }
    false
}

/// `builder.map(content)`: the object `p` is on the start of, written as
/// compact JSON.
fn compact(mut p: Parser<'_>, out: &mut String) {
    out.push('{');
    let mut depth = 1usize;
    // Whether the next token follows a value in its container.
    let mut after_value = false;
    loop {
        let Some(kind) = p.next_token() else {
            return;
        };
        let closing = matches!(kind, Kind::EndObject | Kind::EndArray);
        if after_value && !closing {
            out.push(',');
        }
        match kind {
            Kind::StartObject | Kind::StartArray => {
                out.push(if kind == Kind::StartObject { '{' } else { '[' });
                depth = depth.saturating_add(1);
                after_value = false;
                continue;
            }
            Kind::EndObject | Kind::EndArray => {
                out.push(if kind == Kind::EndObject { '}' } else { ']' });
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return;
                }
            }
            Kind::FieldName => {
                oss_doc::mapping::json::write_str(out, p.text());
                out.push(':');
                after_value = false;
                continue;
            }
            Kind::String => {
                oss_doc::mapping::json::write_str(out, p.text());
            }
            Kind::Number | Kind::Bool => out.push_str(p.text()),
            Kind::Null => out.push_str("null"),
        }
        after_value = true;
    }
}

#[cfg(test)]
#[path = "template_query_tests.rs"]
mod tests;
