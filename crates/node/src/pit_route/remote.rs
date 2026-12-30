//! Views other serverless clusters hold, released or listed through this
//! one: a release names them to the cluster their tag names, and a listing
//! of every view (`_all`) asks every other cluster for its own.

use oss_rest::{Exception, Method, Request, RestError};
use serde::Deserialize;

use super::params::ids_body;

/// One entry of another cluster's release answer.
#[derive(Deserialize)]
pub(super) struct Released {
    pub(super) pit_id: String,
    #[serde(default)]
    pub(super) successful: bool,
}

/// One entry of another cluster's listing, as this server writes it.
#[derive(Deserialize)]
pub(super) struct Listed {
    pub(super) pit_id: String,
    pub(super) keep_alive: u64,
    pub(super) index: String,
}

#[derive(Deserialize)]
struct Pits<T> {
    pits: Vec<T>,
}

/// What each of `ids`, tagged for cluster `tag`, came to when that cluster
/// was asked to release them, and whether it answered: an id it did not
/// answer for, or every id when it could not be asked, is not released.
///
/// # Errors
///
/// A refusal made here (the forward cap, a reservation, a map that does
/// not read), passed on as it is.
pub(super) fn released_there(
    req: &mut Request<'_>,
    tag: &str,
    ids: &[String],
) -> Result<(Vec<bool>, bool), RestError> {
    let body = ids_body(req.body(), ids)?;
    let (answered, asked, read) =
        match kept(req.ask_cluster(tag, (Method::Delete, "/_search/point_in_time", &body)))? {
            Some((200 | 404, read)) => (parse::<Released>(&read), true, read.len()),
            Some((_, read)) => (Vec::new(), false, read.len()),
            None => (Vec::new(), false, 0),
        };
    let came = ids
        .iter()
        .map(|id| {
            answered
                .iter()
                .any(|pit| pit.pit_id == *id && pit.successful)
        })
        .collect();
    // Only flags are kept: the answer's reservation is given back.
    req.body().release(read);
    Ok((came, asked))
}

/// Every other cluster's entries for `method /_search/point_in_time/_all`,
/// in the order the clusters are named.
///
/// # Errors
///
/// A refusal made here, or another cluster's `401`, `403`, `429` or `503`,
/// passed on; a cluster that could not be asked or answered otherwise:
/// `502`.
pub(super) fn all_there<T: for<'de> Deserialize<'de>>(
    req: &mut Request<'_>,
    method: Method,
) -> Result<Vec<T>, RestError> {
    // ALLOC: the entries other clusters answer, each answer at most the
    // forward's read bound and its bytes kept reserved on the request.
    let mut entries = Vec::new();
    for tag in req.other_clusters()? {
        // LIST: one listing in each other cluster, which it makes itself.
        match kept(req.ask_cluster(&tag, (method, "/_search/point_in_time/_all", b"")))? {
            Some((200, read)) => entries.extend(parse::<T>(&read)),
            Some((status @ (401 | 403 | 429 | 503), _)) => {
                return Err(not_read(status, "refused"));
            }
            _ => return Err(not_read(502, "could not be read")),
        }
    }
    Ok(entries)
}

/// An answer, or `None` when the other cluster could not be asked or its
/// answer not read (`502`); a refusal made here is passed on.
fn kept(asked: Result<oss_rest::Asked, RestError>) -> Result<Option<oss_rest::Asked>, RestError> {
    match asked {
        Ok(answer) => Ok(Some(answer)),
        Err(e) if e.status() == 502 => Ok(None),
        Err(e) => Err(e),
    }
}

/// The entries of an answer's `pits`, none when it does not read: strings
/// and numbers of at most the answer's bytes, which stay reserved.
fn parse<T: for<'de> Deserialize<'de>>(read: &[u8]) -> Vec<T> {
    serde_json::from_slice::<Pits<T>>(read).map_or_else(|_| Vec::new(), |p| p.pits)
}

fn not_read(status: u16, how: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::exception(
        status,
        Exception::new(
            "serverless_forward_failed_exception",
            format!("another serverless cluster's points in time {how}"),
        ),
    )
}
