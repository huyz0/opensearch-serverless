//! Request options validated before reading the shard catalog.

use oss_rest::{Exception, Request, RestError};

pub(super) fn help(req: &Request<'_>) -> Result<bool, RestError> {
    if !boolean(req, "help")? {
        return Ok(false);
    }
    req.check_query_params(&[
        "index",
        "local",
        "master_timeout",
        "cluster_manager_timeout",
        "cancel_after_time_interval",
        "size",
        "sort",
        "next_token",
    ])?;
    if req.path_param("index").is_some() {
        // ALLOC: error path; the bounded request path.
        return Err(RestError::illegal_argument(format!(
            "request [{}] contains unrecognized parameter: [index]",
            req.raw_path()
        )));
    }
    Ok(true)
}

fn boolean(req: &Request<'_>, name: &str) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None | Some("false") => Ok(false),
        Some("" | "true") => Ok(true),
        Some(value) => {
            // ALLOC: error path; the bounded boolean parameter.
            Err(RestError::illegal_argument(format!(
                "Failed to parse value [{value}] as only [true] or [false] are allowed."
            )))
        }
    }
}

pub(super) fn check_shard_options(req: &Request<'_>) -> Result<(), RestError> {
    let _ = boolean(req, "local")?;
    for name in [
        "cluster_manager_timeout",
        "master_timeout",
        "cancel_after_time_interval",
    ] {
        if let Some(value) = req.param(name) {
            oss_coordinator::indices::time_value::parse_with_cause(&value, name).map_err(
                |(reason, number)| {
                    let Some(number) = number else {
                        return RestError::illegal_argument(reason);
                    };
                    // ALLOC: error path; one bounded time parameter in the numeric cause.
                    let cause = Exception::new(
                        "number_format_exception",
                        format!("For input string: \"{number}\""),
                    );
                    RestError::exception(
                        400,
                        Exception::new("illegal_argument_exception", reason).caused_by(cause),
                    )
                },
            )?;
        }
    }
    Ok(())
}
