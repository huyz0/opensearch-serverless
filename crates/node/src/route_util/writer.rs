//! What the cluster, health and cat routes share: a refusal as the REST
//! layer's error, a flag read as the shell reads one, and a table sent.

use oss_coordinator::cat::table::Answer;
use oss_coordinator::route::resolve::Refusal;
use oss_rest::{Exception, JSON, Request, Response, RestError};

/// The content type of a text table.
const TEXT: &str = "text/plain; charset=UTF-8";

/// A coordinator refusal as the error the edge answers with.
pub(crate) fn refused(r: Refusal) -> RestError {
    match r.index {
        Some(index) => crate::get_route::index_not_found(&index),
        None => {
            let exception = r
                .meta
                .into_iter()
                .fold(Exception::new(r.kind, r.reason), |e, (key, value)| {
                    e.with_meta(key, oss_rest::Meta::Str(value))
                });
            RestError::exception(r.status, exception)
        }
    }
}

/// An error of this status, type and reason.
pub(crate) fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

/// A catalog change's failure: a refusal the catalog asked for (a slot
/// frozen or sealed for a move) answers as it is, anything else as
/// `status` and `kind`.
pub(crate) fn meta_failed(e: &oss_meta::MetaError, status: u16, kind: &'static str) -> RestError {
    match e {
        oss_meta::MetaError::Refused {
            status,
            kind,
            reason,
        } => refuse(*status, kind, reason.as_str()),
        // ALLOC: error path; one message.
        other => refuse(status, kind, other.to_string()),
    }
}

/// A boolean parameter as `Booleans.parseBoolean` reads it: absent is
/// `default`, and anything but `false`, `0`, `off` and `no` is true, so a
/// bare `?v` is true.
pub(crate) fn flag(req: &Request<'_>, name: &str, default: bool) -> bool {
    match req.param(name) {
        None => default,
        Some(v) => !matches!(&*v, "false" | "0" | "off" | "no"),
    }
}

/// Sends a drawn table: JSON when it is structured, else text.
pub(crate) fn send_table(resp: &mut Response<'_>, answer: &Answer) -> Result<(), RestError> {
    let kind = if answer.structured { JSON } else { TEXT };
    resp.send(200, kind, answer.body.as_bytes())
}

/// A body read as it streams in, its growth reserved first; a body over
/// `max` bytes is refused with `too_big`.
pub(crate) fn read_body(
    req: &mut Request<'_>,
    max: usize,
    too_big: &'static str,
) -> Result<Vec<u8>, RestError> {
    read_body_or(req, max, &|| {
        refuse(400, "illegal_argument_exception", too_big)
    })
}

/// [`read_body`] with the refusal for a body over `max` bytes chosen by the
/// caller.
pub(crate) fn read_body_or(
    req: &mut Request<'_>,
    max: usize,
    too_big: &dyn Fn() -> RestError,
) -> Result<Vec<u8>, RestError> {
    let body = req.body();
    let mut out: Vec<u8> = Vec::new();
    loop {
        let chunk = body.max_chunk();
        let more = out
            .len()
            .saturating_add(chunk)
            .saturating_sub(body.reserved());
        body.reserve(more)?;
        let Some(next) = body.next_chunk()? else {
            break;
        };
        if out.len().saturating_add(next.len()) > max {
            return Err(too_big());
        }
        // ALLOC: the body so far, at most `max`, reserved above.
        out.extend_from_slice(next);
    }
    Ok(out)
}
