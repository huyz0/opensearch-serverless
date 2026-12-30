//! Asynchronous search ids across serverless clusters sharing one endpoint.
//! An id reads `<node>:<number>`; while a slot map is set it is handed out
//! as `<node>:<number>.<cluster>`, so a get or delete reaching another
//! cluster's node is sent to the cluster that runs the job, as a point in
//! time's is. The job registry still knows the id without its tag.

use std::io::Write as _;

use oss_rest::{Continued, JSON, Length, Request, Response, RestError};

use super::render;

/// `id` without its cluster tag, and the tag.
pub(super) fn split(id: &str) -> (&str, Option<&str>) {
    let Some((node, rest)) = id.rsplit_once(':') else {
        return (id, None);
    };
    match rest.split_once('.') {
        Some((number, tag)) if !tag.is_empty() => {
            let own = id
                .get(..node.len().saturating_add(1).saturating_add(number.len()))
                .unwrap_or(id);
            (own, Some(tag))
        }
        _ => (id, None),
    }
}

/// Where the job `id` names runs: its id without the tag when here, `None`
/// once the request was sent to the cluster that runs it.
///
/// # Errors
///
/// A tag naming no cluster this node knows, or a request another cluster
/// sent here: 404, as an id no node holds. The map does not read: 503.
pub(super) fn placed(
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
    id: &str,
) -> Result<Option<String>, RestError> {
    let (own, tag) = split(id);
    match (req.continued(tag)?, tag) {
        // ALLOC: one id a request.
        (Continued::Here, _) => Ok(Some(own.to_owned())),
        (Continued::Elsewhere, Some(tag)) => {
            // ALLOC: one cluster id; a get or delete has no body.
            let tag = tag.to_owned();
            req.send_on(resp, &tag, Vec::new())?;
            Ok(None)
        }
        _ => Err(render::not_found(id)),
    }
}

/// Where this cluster's tag goes in `body`, an answer opening with
/// `{"id":"<id>"`: right after the id, escapes skipped. `None` for any
/// other body.
fn tag_at(body: &[u8]) -> Option<usize> {
    const OPEN: &[u8] = b"{\"id\":\"";
    let rest = body.strip_prefix(OPEN)?;
    let mut escaped = false;
    let end = rest.iter().position(|b| {
        let close = !escaped && *b == b'"';
        escaped = !escaped && *b == b'\\';
        close
    })?;
    Some(OPEN.len().saturating_add(end))
}

/// Sends `body` with `tag` after its id when it opens with one, written in
/// three pieces so the answer is never copied.
pub(super) fn send_tagged(
    resp: &mut Response<'_>,
    status: u16,
    body: &[u8],
    tag: Option<&str>,
) -> Result<(), RestError> {
    let (Some(tag), Some(at)) = (tag, tag_at(body)) else {
        return resp.send(status, JSON, body);
    };
    let (head, tail) = body.split_at(at);
    let len = body.len().saturating_add(tag.len()).saturating_add(1);
    let len = u64::try_from(len).unwrap_or(u64::MAX);
    let mut w = resp.start(status, Some(JSON), Length::Known(len), &[])?;
    w.write_all(head)?;
    w.write_all(b".")?;
    w.write_all(tag.as_bytes())?;
    w.write_all(tail)?;
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_splits_from_its_tag_and_an_untagged_one_stays_whole() {
        assert_eq!(split("n1:7.b"), ("n1:7", Some("b")));
        assert_eq!(split("n.1:7.b"), ("n.1:7", Some("b")));
        assert_eq!(split("n.1:7"), ("n.1:7", None));
        assert_eq!(split("n1:7."), ("n1:7.", None));
        assert_eq!(split("nocolon.b"), ("nocolon.b", None));
    }

    #[test]
    fn the_tag_goes_after_the_id_and_nowhere_else() {
        let body = br#"{"id":"n1:7","state":"RUNNING"}"#;
        assert_eq!(tag_at(body), Some(11));
        assert_eq!(tag_at(br#"{"acknowledged":true}"#), None);
        assert_eq!(tag_at(br#"{"id":"n1"#), None);
        let escaped = br#"{"id":"n\"1:7","x":1}"#;
        assert_eq!(tag_at(escaped), Some(13));
        let slash = br#"{"id":"n\\:7","x":1}"#;
        assert_eq!(tag_at(slash), Some(12));
    }
}
