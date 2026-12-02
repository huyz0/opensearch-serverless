//! `template`: a query held as a template whose `"${name}"` placeholders a
//! search pipeline's processors fill from their context variables.
//!
//! Ported from `TemplateQueryBuilder.fromXContent` and `doRewrite`
//! (server/src/main/java/org/opensearch/index/query/TemplateQueryBuilder.java)
//! at OpenSearch 3.10.0. OpenSearch rewrites the template into the query it
//! holds on the coordinator, before any shard sees it; here it is parsed
//! where it is read, as a `wrapper` is, so what comes back is the held query.
//! No processor here sets context variables, so a template's placeholders
//! stay as written, as Java leaves them when it has none.

use crate::dsl::error::DslError;
use crate::dsl::query::{Query, parse_inner};
use crate::dsl::tokens::{Kind, Parser};

/// `TemplateQueryBuilder.fromXContent` then `doRewrite`: the parser is on
/// the template's start, and ends on its end; the query held is returned.
pub fn parse(p: &mut Parser<'_>) -> Result<Query, DslError> {
    let start = p.clone();
    let mut peek = p.clone();
    if peek.next_token() == Some(Kind::EndObject) {
        p.next_token();
        return Err(DslError::illegal(
            "Template string cannot be empty. A valid template must be provided.",
        ));
    }
    // `parseInnerQueryBuilder` over the template's object, which must hold
    // one query and end with it.
    match parse_inner(p) {
        Ok(q) => Ok(q),
        Err(cause) => {
            // ALLOC: error path; one message, as long as the template.
            let mut reason = String::from("Failed to rewrite template query: ");
            compact(start, &mut reason);
            Err(DslError::Failure(
                DslError::illegal(reason)
                    .into_failure()
                    .caused_by(cause.into_failure()),
            ))
        }
    }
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
                out.push('"');
                crate::template::json_escape(p.text(), out);
                out.push_str("\":");
                after_value = false;
                continue;
            }
            Kind::String => {
                out.push('"');
                crate::template::json_escape(p.text(), out);
                out.push('"');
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
