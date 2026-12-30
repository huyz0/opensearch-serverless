//! Views other serverless clusters hold, released or listed through this
//! one: a release names them to the cluster their tag names, and a listing
//! of every view (`_all`) asks every other cluster for its own.

use oss_rest::{Method, Request, RestError};
use serde_json::Value;

use super::params::ids_body;

/// What each of `ids`, tagged for cluster `tag`, came to when that cluster
/// was asked to release them: an id it did not answer for, or every id
/// when it could not be asked, is not released.
///
/// # Errors
///
/// Only the reservation of the question's body.
pub(super) fn released_there(
    req: &mut Request<'_>,
    tag: &str,
    ids: &[String],
) -> Result<Vec<bool>, RestError> {
    let body = ids_body(req.body(), ids)?;
    let answered = match req.ask_cluster(tag, (Method::Delete, "/_search/point_in_time", &body)) {
        Ok((200 | 404, read)) => pits(&read),
        _ => Vec::new(),
    };
    Ok(ids
        .iter()
        .map(|id| {
            answered
                .iter()
                .any(|pit| pit["pit_id"] == id.as_str() && pit["successful"] == true)
        })
        .collect())
}

/// Every other cluster's answer to `method /_search/point_in_time/_all`:
/// the entries of each one's `pits`, in the order the clusters are named.
///
/// # Errors
///
/// A cluster that could not be asked, or did not answer `200`, fails the
/// listing: `502`.
pub(super) fn all_there(req: &mut Request<'_>, method: Method) -> Result<Vec<Value>, RestError> {
    // ALLOC: the entries other clusters answer, each answer at most the
    // forward's read bound.
    let mut entries = Vec::new();
    for tag in req.other_clusters() {
        // LIST: one listing in each other cluster, which it makes itself.
        match req.ask_cluster(&tag, (method, "/_search/point_in_time/_all", b"")) {
            Ok((200, read)) => entries.extend(pits(&read)),
            _ => {
                return Err(RestError::exception(
                    502,
                    oss_rest::Exception::new(
                        "serverless_forward_failed_exception",
                        "another serverless cluster's points in time could not be read",
                    ),
                ));
            }
        }
    }
    Ok(entries)
}

/// The entries of an answer's `pits`, none when it does not read.
fn pits(read: &[u8]) -> Vec<Value> {
    match serde_json::from_slice::<Value>(read) {
        Ok(Value::Object(mut answer)) => match answer.remove("pits") {
            Some(Value::Array(pits)) => pits,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}
