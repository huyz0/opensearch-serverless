//! What a mapping update does to the stored mapping: the body it needs, the
//! merge over what is stored, whether anything changed, and the status each
//! refusal answers with.

use oss_doc::mapping::{Limits, Mapping, MappingError, ParseOptions};

use crate::route::resolve::Refusal;

/// How many times the descriptor swap is tried before the update is a conflict.
pub const ATTEMPTS: u32 = 4;

/// What to do with the stored mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MappingPlan {
    /// The update changes nothing: acknowledge it and write nothing.
    Unchanged,
    /// Store this mapping, as JSON without the `_doc` wrapper.
    Replace(String),
}

/// The HTTP status a mapping refusal of type `ty` answers with.
pub fn status_of(ty: &str) -> u16 {
    match ty {
        "mapper_exception" => 500,
        "circuit_breaking_exception" => 429,
        oss_doc::mapping::UNSUPPORTED => 501,
        _ => 400,
    }
}

fn refusal(error: MappingError) -> Refusal {
    Refusal::new(status_of(error.ty), error.ty, error.reason)
}

/// Merges `body` over the `current` stored mapping.
///
/// # Errors
///
/// A [`Refusal`] for a missing body, a stored mapping or body that does not
/// parse, and a conflict the merge refuses.
pub fn plan(current: Option<&str>, body: Option<&[u8]>) -> Result<MappingPlan, Refusal> {
    plan_with(current, body, ParseOptions::default())
}

/// As [`plan`], for a body that may hold what `options` says the node indexes.
///
/// # Errors
///
/// As [`plan`].
pub fn plan_with(
    current: Option<&str>,
    body: Option<&[u8]>,
    options: ParseOptions,
) -> Result<MappingPlan, Refusal> {
    plan_with_reservation(current, body, options, &mut |_| Ok(()))
}

/// As [`plan_with`], reserving temporary legacy-template comparison heap only
/// when comparison is reached. A later callback may replace its earlier permit.
///
/// # Errors
/// As [`plan_with`], including the callback's refusal.
pub fn plan_with_reservation(
    current: Option<&str>,
    body: Option<&[u8]>,
    options: ParseOptions,
    reserve: &mut dyn FnMut(usize) -> Result<(), MappingError>,
) -> Result<MappingPlan, Refusal> {
    plan_limited(current, body, options, Limits::default(), reserve)
}

/// As [`plan_with_reservation`], for an index whose mapping limits are
/// `limits` (`index.mapping.total_fields.limit` and the other two).
///
/// # Errors
/// As [`plan_with_reservation`].
pub fn plan_limited(
    current: Option<&str>,
    body: Option<&[u8]>,
    options: ParseOptions,
    limits: Limits,
    reserve: &mut dyn FnMut(usize) -> Result<(), MappingError>,
) -> Result<MappingPlan, Refusal> {
    let body = body.filter(|b| !b.is_empty());
    let Some(body) = body else {
        return Err(Refusal::new(
            400,
            "missing_body",
            "a mapping body is required",
        ));
    };
    let stored = Mapping::from_descriptor(current)
        .map_err(refusal)?
        .with_limits(limits);
    let update = stored
        .parse_update_with_reservation(body, options, reserve)
        .map_err(refusal)?;
    let merged = stored.merge(&update).map_err(refusal)?.to_json();
    if current.is_some() && merged == stored.to_json() {
        return Ok(MappingPlan::Unchanged);
    }
    Ok(MappingPlan::Replace(merged))
}
