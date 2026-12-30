//! Where a continuation (a point in time, a scroll) a request names is
//! served, when its id carries the tag of the serverless cluster that holds
//! its view.

use oss_format::split_view_tag;
use oss_rest::{Continued, Request, RestError};

/// The cluster every one of `ids` is tagged for, when that is one other
/// serverless cluster that serves them.
///
/// # Errors
///
/// As [`Request::continued`].
pub(crate) fn one_elsewhere<S: AsRef<str>>(
    req: &Request<'_>,
    ids: &[S],
) -> Result<Option<String>, RestError> {
    let mut one: Option<&str> = None;
    for id in ids {
        let (_, tag) = split_view_tag(id.as_ref());
        let Some(tag) = tag else {
            return Ok(None);
        };
        match one {
            Some(seen) if seen != tag => return Ok(None),
            Some(_) => {}
            None => one = Some(tag),
        }
    }
    match one {
        Some(tag) if req.continued(Some(tag))? == Continued::Elsewhere => {
            // ALLOC: one cluster id.
            Ok(Some(tag.to_owned()))
        }
        _ => Ok(None),
    }
}

/// Where the view a continuation names is served.
#[cfg(feature = "reader")]
pub(crate) enum Placed<'a> {
    /// Here, under the id the store knows.
    Here(&'a str),
    /// Nowhere: it answers as a missing view.
    Missing,
    /// Sent to the cluster that holds it, and its answer relayed.
    Sent,
}

/// Places the view `id` names by its tag before anything reads it: another
/// cluster's is sent there with `body`, the request's body as read.
///
/// # Errors
///
/// As [`Request::continued`] and [`Request::send_on`].
#[cfg(feature = "reader")]
pub(crate) fn place_or_send<'a>(
    req: &mut Request<'_>,
    resp: &mut oss_rest::Response<'_>,
    id: &'a str,
    body: Vec<u8>,
) -> Result<Placed<'a>, RestError> {
    let (own, tag) = split_view_tag(id);
    match (req.continued(tag)?, tag) {
        (Continued::Here, _) => Ok(Placed::Here(own)),
        (Continued::Elsewhere, Some(tag)) => {
            req.send_on(resp, tag, body)?;
            Ok(Placed::Sent)
        }
        _ => Ok(Placed::Missing),
    }
}
