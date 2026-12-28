//! `collapse`: `CollapseBuilder`'s object parser at OpenSearch 3.10.0.

use crate::dsl::error::DslError;
use crate::dsl::queries::inner_hits::{InnerHits, parse_inner_hits};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::int_value;

/// A parsed `collapse`.
#[derive(Clone, Debug, PartialEq)]
pub struct Collapse {
    /// The keyword or number field whose values group the hits.
    pub field: String,
    /// The definitions each group's hit is expanded by, in order; each has a name.
    pub inner_hits: Vec<InnerHits>,
}

/// One `inner_hits` definition of a collapse, the parser on its start, added
/// to `out`: a name is required and unique.
fn push_inner(p: &mut Parser<'_>, out: &mut Vec<InnerHits>) -> Result<(), DslError> {
    let hits = parse_inner_hits(p)?;
    let Some(name) = hits.name.as_deref() else {
        return Err(DslError::illegal("[collapse] [inner_hits] needs a [name]"));
    };
    if out.iter().any(|h| h.name.as_deref() == Some(name)) {
        return Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("[inner_hits] already contains an entry for key [{name}]"),
        ));
    }
    // ALLOC: one definition, bounded by the request body.
    out.push(hits);
    Ok(())
}

/// The `collapse` object, the parser on its start.
///
/// # Errors
///
/// A [`DslError`] for what stock refuses, and for an `inner_hits` without a
/// name or with a name already given.
pub fn parse(p: &mut Parser<'_>) -> Result<Collapse, DslError> {
    let mut field = None;
    // ALLOC: empty until a definition is read.
    let mut inner_hits = Vec::new();
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(k) if k.is_value() && current == "field" => {
                // ALLOC: one name a collapse.
                field = Some(p.text().to_owned());
            }
            Some(k) if k.is_value() && current == "max_concurrent_group_searches" => {
                if int_value(p)? < 1 {
                    return Err(DslError::illegal(
                        "maxConcurrentGroupRequests` must be positive",
                    ));
                }
            }
            Some(Kind::StartObject) if current == "inner_hits" => {
                push_inner(p, &mut inner_hits)?;
            }
            Some(Kind::StartArray) if current == "inner_hits" => loop {
                match p.next_token() {
                    Some(Kind::EndArray) | None => break,
                    Some(Kind::StartObject) => push_inner(p, &mut inner_hits)?,
                    Some(_) => {
                        return Err(DslError::parsing(
                            p.location(),
                            "Invalid token in inner_hits array",
                        ));
                    }
                }
            },
            Some(_) => {
                return Err(DslError::xcontent(
                    p.location(),
                    // ALLOC: error path; one message.
                    &format!("[collapse] unknown field [{current}]"),
                    None,
                ));
            }
        }
    }
    match field {
        None => Err(DslError::illegal("Required [field]")),
        Some(f) if f.is_empty() => Err(DslError::illegal("field name is null or empty")),
        Some(field) => Ok(Collapse { field, inner_hits }),
    }
}
