//! Where a continuation (a point in time, a scroll) a request names is
//! served, when its id carries the tag of the serverless cluster that holds
//! its view.

use oss_format::split_view_tag;
use oss_rest::{Body, Continued, Request, RestError};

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

/// A body `{"<field>":[ids]}`, its bytes reserved first.
///
/// # Errors
///
/// The reservation refused.
pub(crate) fn ids_body<S: AsRef<str>>(
    reserve: &mut Body<'_>,
    field: &str,
    ids: &[S],
) -> Result<Vec<u8>, RestError> {
    // An escaped character takes at most six bytes.
    let bytes = ids
        .iter()
        .map(|id| id.as_ref().len().saturating_mul(6).saturating_add(3))
        .sum::<usize>()
        .saturating_add(field.len().saturating_add(8));
    reserve.reserve(bytes)?;
    // ALLOC: the ids named, escaped, reserved above.
    let mut body = Vec::with_capacity(bytes);
    body.extend_from_slice(b"{\"");
    body.extend_from_slice(field.as_bytes());
    body.extend_from_slice(b"\":[");
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            body.push(b',');
        }
        // Writing to a Vec does not fail.
        let _ = oss_rest::write_json_str(&mut body, id.as_ref());
    }
    body.extend_from_slice(b"]}");
    Ok(body)
}

/// Clears the scrolls `ids` name, each with its view in `views`: other
/// clusters' there, one question a cluster, then this cluster's views by
/// `release`. How many were freed, and whether every cluster asked
/// answered.
///
/// # Errors
///
/// As [`freed_elsewhere`] and `release`.
#[cfg(feature = "reader")]
pub(crate) fn cleared(
    req: &mut Request<'_>,
    (ids, mut views): (&[String], Vec<String>),
    release: impl FnOnce(&mut Request<'_>, &[String]) -> Result<usize, RestError>,
) -> Result<(usize, bool), RestError> {
    let (there, asked) = freed_elsewhere(req, ids, &views)?;
    views.sort_unstable();
    views.dedup();
    let here = release(req, &views)?;
    Ok((here.saturating_add(there), asked))
}

/// Clears each scroll of `ids` whose view (`views`, one for each) another
/// serverless cluster holds there, one question a cluster: how many were
/// freed, and whether every cluster asked answered.
///
/// # Errors
///
/// As [`Request::continued`], and the reservation of a question's body.
#[cfg(feature = "reader")]
fn freed_elsewhere(
    req: &mut Request<'_>,
    ids: &[String],
    views: &[String],
) -> Result<(usize, bool), RestError> {
    // ALLOC: one group a cluster, its ids at most the ids named.
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    for (id, view) in ids.iter().zip(views) {
        let Some(tag) = split_view_tag(view).1 else {
            continue;
        };
        if req.continued(Some(tag))? != Continued::Elsewhere {
            continue;
        }
        match groups.iter_mut().find(|(seen, _)| seen == tag) {
            Some((_, named)) => named.push(id),
            // ALLOC: one cluster id.
            None => groups.push((tag.to_owned(), vec![id])),
        }
    }
    let (mut freed, mut answered) = (0usize, true);
    for (tag, named) in groups {
        let body = ids_body(req.body(), "scroll_id", &named)?;
        let asked = req.ask_cluster(&tag, (oss_rest::Method::Delete, "/_search/scroll", &body));
        req.body().release(body.capacity());
        drop(body);
        let read = match asked {
            Ok((200, read)) => {
                match num_freed(&read) {
                    Some(n) => freed = freed.saturating_add(n),
                    None => answered = false,
                }
                read.len()
            }
            // None of them was there: an answer, whatever its body.
            Ok((404, read)) => read.len(),
            Ok((_, read)) => {
                answered = false;
                read.len()
            }
            // A cluster that could not be asked; a refusal made here is
            // passed on.
            Err(e) if e.status() == 502 => {
                answered = false;
                0
            }
            Err(e) => return Err(e),
        };
        // Only the count is kept: the answer's reservation is given back.
        req.body().release(read);
    }
    Ok((freed, answered))
}

/// The `num_freed` of a clear's answer, `None` when it does not read. A
/// clear's answer is a few bytes: a longer one is not read.
#[cfg(feature = "reader")]
fn num_freed(read: &[u8]) -> Option<usize> {
    if read.len() > 1 << 10 {
        return None;
    }
    // ALLOC: an answer of at most 1 KiB.
    let answer = serde_json::from_slice::<serde_json::Value>(read).ok()?;
    let n = answer.get("num_freed")?.as_u64()?;
    Some(usize::try_from(n).unwrap_or(usize::MAX))
}
