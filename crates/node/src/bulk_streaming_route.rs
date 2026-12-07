//! Request validation and transport admission for Streaming Bulk.

use std::sync::Arc;
use std::time::Duration;

use super::BulkService;

#[path = "bulk_streaming_duplex.rs"]
mod duplex;

use oss_coordinator::indices::time_value::{TimeValue, parse_with_cause};
use oss_rest::{Exception, Method, Request, Response, RestError, RouteError, Router};

use crate::route_util::refuse;

const PARAMETERS: &[&str] = &[
    "index",
    "routing",
    "pipeline",
    "wait_for_active_shards",
    "require_alias",
    "timeout",
    "refresh",
    "batch_interval",
    "batch_size",
];

pub(super) fn routes(mut router: Router, service: &Arc<BulkService>) -> Result<Router, RouteError> {
    for method in [Method::Post, Method::Put] {
        for path in ["/_bulk/stream", "/{index}/_bulk/stream"] {
            let service = Arc::clone(service);
            router = router.route_with_deferred_query_params(
                method,
                path,
                PARAMETERS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| serve(&service, req, resp),
            )?;
        }
    }
    Ok(router)
}

fn serve(
    service: &BulkService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let options = req.raw_query().len().saturating_mul(8);
    req.body().reserve(options)?;
    if let Some(value) = req.param("require_alias")
        && !matches!(value.as_ref(), "" | "true" | "false")
    {
        // ALLOC: one diagnostic with the admitted boolean text.
        return Err(RestError::illegal_argument(format!(
            "Failed to parse value [{value}] as only [true] or [false] are allowed."
        )));
    }
    time(req, "timeout")?;
    let interval = time(req, "batch_interval")?;
    let size = req.param("batch_size").map_or(Ok(1), |value| {
        value.parse::<i32>().map_err(|_| {
            // ALLOC: one diagnostic with the admitted integer text.
            numeric_error(
                format!("Failed to parse int parameter [batch_size] with value [{value}]"),
                &value,
            )
        })
    })?;
    if let Some(interval) = interval
        && interval.nanos() <= 0
    {
        // ALLOC: one diagnostic for the fixed-size interval.
        return Err(RestError::illegal_argument(format!(
            "The batch_interval value should be non-negative [{}ms].",
            interval.millis()
        )));
    }
    if size <= 0 {
        // ALLOC: one diagnostic for the fixed-size batch count.
        return Err(RestError::illegal_argument(format!(
            "The batch_size value should be non-negative [{size}]."
        )));
    }
    req.check_query_params(&[])?;
    if service.streaming {
        let explicit_size = req.param("batch_size").is_some();
        let count = usize::try_from(size).unwrap_or(1);
        let batch = duplex::Batching {
            pieces: (explicit_size || interval.is_none()).then_some(count),
            interval: interval
                .map(|value| Duration::from_nanos(u64::try_from(value.nanos()).unwrap_or(0))),
        };
        return duplex::stream(service, req, resp, batch);
    }
    Err(refuse(
        400,
        "action_request_validation_exception",
        "Validation Failed: 1: Unable to initiate request / response streaming over non-streaming channel;",
    ))
}

fn time(req: &Request<'_>, name: &str) -> Result<Option<TimeValue>, RestError> {
    req.param(name)
        .map(|text| {
            parse_with_cause(&text, name).map_err(|(reason, number)| match number {
                Some(number) => numeric_error(reason, &number),
                None => RestError::illegal_argument(reason),
            })
        })
        .transpose()
}

fn numeric_error(reason: String, input: &str) -> RestError {
    // ALLOC: one number-format cause based on the admitted parameter.
    let cause = Exception::new(
        "number_format_exception",
        format!("For input string: \"{input}\""),
    );
    RestError::exception(
        400,
        Exception::new("illegal_argument_exception", reason).caused_by(cause),
    )
}
