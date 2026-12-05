//! The `knn` query's `method_parameters` and `rescore`, parsed as the
//! plugin's `KNNQueryBuilder.fromXContent` parses them on the Lucene engine
//! (fixtures/compat/knn-options/knn-lucene-query-options.json).

use super::{failed, wrong_type};
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value};
use oss_rest::json::Location;

/// The smallest `rescore.oversample_factor` (`KNNConstants.MIN_OVERSAMPLE_FACTOR`).
const MIN_OVERSAMPLE: f32 = 1.0;
/// The largest one (`KNNConstants.MAX_OVERSAMPLE_FACTOR`).
const MAX_OVERSAMPLE: f32 = 100.0;

/// What `method_parameters` named.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MethodParameters {
    /// `ef_search`, how many candidates the graph walk keeps.
    pub ef_search: Option<i32>,
    /// `nprobes`, which only an IVF method takes.
    pub nprobes: Option<i32>,
}

/// The caller's rescore choice, including stock's dimension-dependent default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rescore {
    /// Explicitly disabled.
    Disabled,
    /// `true`: stock selects its factor from the vector dimension.
    Default,
    /// An object, with factor 1 when its factor was omitted.
    Factor(f32),
}

/// Where the parser's current token ends, which is where OpenSearch's
/// `parser.getCurrentLocation()` stands once it has read the token.
fn token_end(p: &Parser<'_>) -> Location {
    let at = p.location();
    let quotes = if p.current_token() == Some(Kind::String) {
        2
    } else {
        0
    };
    Location {
        line: at.line,
        column: at
            .column
            .saturating_add(u64::try_from(p.text().len()).unwrap_or(0))
            .saturating_add(quotes),
    }
}

/// `[knn] failed to parse field [method_parameters]` caused by a
/// `parsing_exception` at `at`.
fn method_failure(at: Location, reason: &str) -> DslError {
    DslError::xcontent(
        at,
        "[knn] failed to parse field [method_parameters]",
        Some(DslError::parsing(at, reason)),
    )
}

/// An integer parameter's value: the parser is on it.
fn integer(p: &Parser<'_>, name: &str) -> Result<i32, DslError> {
    let text = p.text();
    match (p.current_token(), text.parse::<i32>()) {
        (Some(Kind::Number), Ok(n)) => Ok(n),
        // A string holding an integer, or an integer past 32 bits, is not
        // among the recorded answers.
        // ALLOC: error path; one message.
        (Some(Kind::String), Ok(_)) => Err(DslError::unsupported(&format!(
            "[knn] a string [{name}] value"
        ))),
        (Some(Kind::Number), Err(_)) if text.bytes().all(|b| b == b'-' || b.is_ascii_digit()) => {
            // ALLOC: error path; one message.
            Err(DslError::unsupported(&format!(
                "[knn] [{name}] outside 32 bits"
            )))
        }
        // ALLOC: error path; one message.
        _ => Err(method_failure(
            token_end(p),
            &format!("{name} value must be an integer"),
        )),
    }
}

/// The `method_parameters` object: the parser is on its start.
pub fn method_parameters(p: &mut Parser<'_>) -> Result<MethodParameters, DslError> {
    let mut out = MethodParameters::default();
    let mut name = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => name = p.text(),
            Some(Kind::StartObject | Kind::StartArray) => {
                return Err(DslError::unsupported(
                    // ALLOC: error path; one message.
                    &format!("[knn] a [method_parameters] [{name}] that is not a number"),
                ));
            }
            Some(_) => {
                let slot = match name {
                    "ef_search" => &mut out.ef_search,
                    "nprobes" => &mut out.nprobes,
                    _ => {
                        return Err(method_failure(
                            token_end(p),
                            // ALLOC: error path; one message.
                            &format!("[knn] unknown method parameter found [{name}]"),
                        ));
                    }
                };
                if slot.is_some() {
                    return Err(DslError::unsupported(
                        // ALLOC: error path; one message.
                        &format!("a repeated [method_parameters] [{name}]"),
                    ));
                }
                *slot = Some(integer(p, name)?);
            }
        }
    }
    if out == MethodParameters::default() {
        return Err(method_failure(
            p.location(),
            "method_parameters cannot be empty",
        ));
    }
    Ok(out)
}

/// The `rescore` value, whose first token the parser is on: `true`, `false`
/// or an object with `oversample_factor`. A default-enabled choice stays
/// distinct from an explicit factor for dimension-dependent execution.
pub fn rescore(p: &mut Parser<'_>, kind: Kind) -> Result<Rescore, DslError> {
    match kind {
        Kind::Bool => Ok(if bool_value(p)? {
            Rescore::Default
        } else {
            Rescore::Disabled
        }),
        Kind::StartObject => {
            let mut factor = None;
            loop {
                match p.next_token() {
                    Some(Kind::EndObject) | None => {
                        return Ok(Rescore::Factor(factor.unwrap_or(1.0)));
                    }
                    Some(Kind::FieldName) if p.text() == "oversample_factor" => {
                        if !matches!(p.next_token(), Some(Kind::Number)) {
                            return Err(DslError::unsupported(
                                "[knn] a [rescore] [oversample_factor] that is not a number",
                            ));
                        }
                        if factor.is_some() {
                            return Err(DslError::unsupported(
                                "a repeated [rescore] [oversample_factor]",
                            ));
                        }
                        factor = Some(float_value(p).map_err(|e| failed(p, "rescore", e))?);
                    }
                    Some(Kind::FieldName) => {
                        let at = p.location();
                        let unknown = DslError::xcontent(
                            at,
                            // ALLOC: error path; one message.
                            &format!("[rescore] unknown field [{}]", p.text()),
                            None,
                        );
                        // The wrapper stands on the value the field names.
                        p.next_token();
                        return Err(DslError::xcontent(
                            p.location(),
                            "[knn] failed to parse field [rescore]",
                            Some(unknown),
                        ));
                    }
                    Some(_) => return Err(wrong_type(p, "rescore", Kind::StartObject)),
                }
            }
        }
        other => Err(wrong_type(p, "rescore", other)),
    }
}

/// The checks the plugin's `RescoreContext` makes on an oversample factor.
pub fn check_rescore(factor: Option<f32>) -> Result<(), DslError> {
    let Some(factor) = factor else {
        return Ok(());
    };
    let bound = if factor < MIN_OVERSAMPLE {
        // ALLOC: error path; one message.
        format!("Oversample factor [{factor:.6}] cannot be less than [{MIN_OVERSAMPLE:.6}]")
    } else if factor > MAX_OVERSAMPLE {
        // ALLOC: error path; one message.
        format!("Oversample factor [{factor:.6}] cannot be more than [{MAX_OVERSAMPLE:.6}]")
    } else {
        return Ok(());
    };
    // ALLOC: error path; one message.
    Err(DslError::illegal(format!(
        "[knn] errors in rescore parameter [Validation Failed: 1: {bound};]"
    )))
}

/// The checks the plugin makes on `method_parameters` while building the query.
pub fn check_method(method: &MethodParameters) -> Result<(), DslError> {
    if method.ef_search.is_some_and(|n| n <= 0) {
        return Err(DslError::illegal(
            "[knn] errors in method parameter [Validation Failed: 1: Validation Failed: 1: \
             ef_search should be greater than 0;;]",
        ));
    }
    if method.nprobes.is_some_and(|n| n <= 0) {
        return Err(DslError::unsupported("[knn] a non-positive [nprobes]"));
    }
    Ok(())
}
