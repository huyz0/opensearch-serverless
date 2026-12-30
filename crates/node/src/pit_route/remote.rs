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
    let asked = kept(req.ask_cluster(tag, (Method::Delete, "/_search/point_in_time", &body)));
    req.body().release(body.capacity());
    drop(body);
    // An answer that does not read is no answer.
    let (answered, read) = match asked? {
        Some((200, read)) => (parse::<Released>(req, &read)?, read.len()),
        // None of them was there: an answer, whatever its body.
        Some((404, read)) => (Some(Vec::new()), read.len()),
        Some((_, read)) => (None, read.len()),
        None => (None, 0),
    };
    let asked = answered.is_some();
    // ALLOC: the owner's entries, reserved by `parse`.
    let answered = answered.unwrap_or_default();
    let came = ids
        .iter()
        .map(|id| {
            answered
                .iter()
                .any(|pit| pit.pit_id == *id && pit.successful)
        })
        .collect();
    // Only flags are kept: the answer's and its entries' reservations are
    // given back.
    req.body()
        .release(read.saturating_add(answered.capacity().saturating_mul(size_of::<Released>())));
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
) -> Result<Vec<Vec<T>>, RestError> {
    // ALLOC: one list a cluster, at most MAX_CLUSTERS; each list's entries
    // reserved beside the answer they came from.
    let mut entries = Vec::new();
    for tag in req.other_clusters()? {
        // LIST: one listing in each other cluster, which it makes itself.
        match kept(req.ask_cluster(&tag, (method, "/_search/point_in_time/_all", b"")))? {
            Some((200, read)) => {
                // The strings are within the answer's bytes, kept reserved;
                // the entries are reserved by `parse`.
                let Some(listed) = parse::<T>(req, &read)? else {
                    return Err(not_read(502, "could not be read"));
                };
                entries.push(listed);
            }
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

/// The smallest entry an answer can hold, `{"pit_id":""}`.
const MIN_ENTRY: usize = 13;

/// The entries of an answer's `pits`, `None` when it does not read. Room
/// for as many entries as the answer can hold, and their list doubling, is
/// reserved before it is read; what the entries do not take is given back,
/// and they stay reserved.
///
/// # Errors
///
/// The reservation refused.
fn parse<T: for<'de> Deserialize<'de>>(
    req: &mut Request<'_>,
    read: &[u8],
) -> Result<Option<Vec<T>>, RestError> {
    let most = (read.len() / MIN_ENTRY)
        .saturating_add(1)
        .saturating_mul(2)
        .saturating_mul(size_of::<T>());
    req.body().reserve(most)?;
    // ALLOC: at most `most`, reserved above; strings within `read`.
    let parsed = serde_json::from_slice::<Pits<T>>(read).ok().map(|p| p.pits);
    let kept = parsed
        .as_ref()
        .map_or(0, |p| p.capacity().saturating_mul(size_of::<T>()));
    req.body().release(most.saturating_sub(kept));
    Ok(parsed)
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
