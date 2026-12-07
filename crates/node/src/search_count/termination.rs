//! Parses and reports the Count query cutoff.

use oss_rest::{Exception, Request, RestError};

/// The stock cutoff is an integer; zero leaves counting unlimited.
pub(super) fn terminate_after_param(req: &Request<'_>) -> Result<u64, RestError> {
    let Some(raw) = req.param("terminate_after") else {
        return Ok(0);
    };
    let cutoff = raw
        .parse::<i32>()
        .map_err(|_| invalid_number("int", "terminate_after", &raw))?;
    u64::try_from(cutoff).map_err(|_| RestError::illegal_argument("terminateAfter must be > 0"))
}

/// The minimum score the user asked Count to apply.
pub(super) fn min_score_param(req: &Request<'_>) -> Result<Option<f32>, RestError> {
    let Some(raw) = req.param("min_score") else {
        return Ok(None);
    };
    match raw.trim().parse::<f32>() {
        Ok(value) if value.is_finite() => Ok((value != -1.0).then_some(value)),
        _ => Err(invalid_number("float", "min_score", &raw)),
    }
}

fn invalid_number(kind: &str, parameter: &str, raw: &str) -> RestError {
    // ALLOC: the bounded URL value in its diagnostic and parse cause.
    let cause = Exception::new(
        "number_format_exception",
        format!("For input string: \"{raw}\""),
    );
    RestError::exception(
        400,
        Exception::new(
            "illegal_argument_exception",
            format!("Failed to parse {kind} parameter [{parameter}] with value [{raw}]"),
        )
        .caused_by(cause),
    )
}

pub(super) fn termination_field(cutoff: u64, terminated: Option<bool>) -> &'static str {
    if cutoff == 0 {
        return "";
    }
    match terminated {
        Some(true) => "\"terminated_early\":true,",
        Some(false) => "\"terminated_early\":false,",
        None => "\"terminated_early\":null,",
    }
}
