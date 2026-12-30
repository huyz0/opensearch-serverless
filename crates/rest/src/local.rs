//! A call into a running server's own routes with no socket.
//!
//! A node's background work (an index lifecycle step, say) does what a route
//! does, and the route's checks and effects are the routes'. [`Local::call`]
//! hands the same router a synthesized request and collects what it writes:
//! the path, query and body are checked as a request's are, the handler is the
//! route's own, and its memory is charged to the server's pools. The caller is
//! internal: the guard and the authorizer, which decide who may reach a node
//! from outside, are not asked, and the request's principal is `internal`.

use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

use oss_mem::Pool;

use crate::body::{BREAKER_LABEL, Body, Framing};
use crate::checks::{check_params, content_type as check_content_type};
use crate::error::{Exception, RestError};
use crate::guard::Identity;
use crate::head::Head;
use crate::inbound::Source;
use crate::method::Method;
use crate::query::{QueryParams, decode_component};
use crate::request::Request;
use crate::response::Response;
use crate::router::Resolved;
use crate::shared::Shared;

/// The most bytes of a reply a local call collects.
const MAX_REPLY_BYTES: usize = 8 << 20;

/// Who a local request acts as.
const INTERNAL: &str = "internal";

/// What a route answered.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    /// The HTTP status.
    pub status: u16,
    /// The body.
    pub body: Vec<u8>,
}

/// A handle that calls the routes of the server it came from.
#[derive(Clone)]
pub struct Local {
    shared: Arc<Shared>,
    allowed: Arc<[(Method, &'static str)]>,
}

impl Local {
    pub(crate) fn new(shared: Arc<Shared>, allowed: &[(Method, &'static str)]) -> Self {
        Self {
            shared,
            // ALLOC: one list for the life of the handle, as long as the caller's allowlist.
            allowed: allowed.into(),
        }
    }

    /// Calls `method` on `target` (path and query) with `body`, whose
    /// `content_type` is required when there is one.
    ///
    /// Only a route whose method and template are on the handle's allowlist
    /// runs; a target built from stored data cannot reach another route.
    /// An `Err` from a handler that had begun answering (a stream, or a
    /// reply past the cap) means the outcome is unknown: the route's effects
    /// may have happened.
    ///
    /// # Errors
    ///
    /// The refusal a request would get before its handler runs (no such
    /// route, a query parameter the route does not take, a body without a
    /// content type or over the limit, no memory for it). A handler's own
    /// refusal is a [`Reply`] with its status, as it is on the wire.
    pub fn call(
        &self,
        method: Method,
        target: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<Reply, RestError> {
        let c = &self.shared.config;
        let plain = |t: &str| t.bytes().all(|b| b.is_ascii_graphic());
        if !plain(target)
            || content_type.is_some_and(|ct| !ct.bytes().all(|b| b == b' ' || b.is_ascii_graphic()))
        {
            return Err(RestError::invalid_uri());
        }
        if u64::try_from(body.len()).unwrap_or(u64::MAX) > c.max_content_length {
            return Err(RestError::too_large());
        }
        if !body.is_empty() && content_type.is_none() {
            return Err(RestError::simple(406, "Content-Type header is missing"));
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        // ALLOC: one head a call, bounded by the target and the content type.
        let mut raw = format!("{} {target} HTTP/1.1\r\nhost: local\r\n", method.as_str());
        if let Some(ct) = content_type {
            raw.push_str("content-type: ");
            raw.push_str(ct);
            raw.push_str("\r\n");
        }
        // ALLOC: one short header line a call.
        raw.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
        let head_buf = raw.into_bytes();
        // ALLOC: one head a call, max_headers pairs.
        let mut head = Head::new(c.max_headers);
        head.parse(&head_buf, head_buf.len())?;
        // ALLOC: the path parameters of one route, at most MAX_SEGMENTS.
        let mut bound = Vec::new();
        let route = match self.shared.router.resolve(Some(method), path, &mut bound) {
            Resolved::Found(route) => route,
            Resolved::OtherMethods(allowed) => {
                return Err(RestError::method_not_allowed(target, Some(method), allowed));
            }
            Resolved::NotFound => {
                return Err(match decode_component(path, false) {
                    Ok(p) => RestError::no_handler(&p, method),
                    Err(_) => RestError::invalid_uri(),
                });
            }
        };
        if !self.allowed.contains(&(method, route.pattern())) {
            return Err(RestError::simple(
                403,
                "this route is not open to local calls",
            ));
        }
        if !body.is_empty() {
            check_content_type(&head, &head_buf)?;
        }
        // ALLOC: one list a call, max_query_params pairs.
        let mut params = QueryParams::with_capacity(c.max_query_params);
        check_params(&mut params, &bound, route, path, query)?;

        // What the call holds is charged to the request-body pool, as a
        // connection's write buffer and body buffer are.
        let write_len = c.write_buffer_size;
        let _held = self
            .shared
            .budget
            .try_reserve(Pool::RequestBodies, write_len)
            .map_err(|e| RestError::circuit_breaking(&e, BREAKER_LABEL))?;
        // The reply is held whole up to the cap, so its bytes are reserved up front.
        let _reply_held = self
            .shared
            .budget
            .try_reserve(Pool::RequestBodies, MAX_REPLY_BYTES)
            .map_err(|e| RestError::circuit_breaking(&e, BREAKER_LABEL))?;
        // ALLOC: one write buffer a call, write_buffer_size, reserved above.
        let mut write_buf = vec![0u8; write_len];
        let buffer = if body.is_empty() {
            None
        } else {
            Some(
                self.shared
                    .bodies
                    .checkout(c.body_wait)
                    .map_err(|e| RestError::circuit_breaking(&e, BREAKER_LABEL))?,
            )
        };
        let framing = if body.is_empty() {
            Framing::Empty
        } else {
            Framing::Length(u64::try_from(body.len()).unwrap_or(u64::MAX))
        };
        let mut source = Slice { data: body, at: 0 };
        let mut req = Request {
            method,
            route,
            path,
            query,
            params: &params,
            path_params: &bound,
            head: &head,
            principal: Some(Identity::stored(Arc::from(INTERNAL))),
            head_buf: &head_buf,
            body: Body::new(
                &mut source,
                framing,
                buffer,
                c.max_content_length,
                c.max_header_bytes,
                &self.shared.budget,
            ),
            renamed: None,
            index_map: None,
            item_place: None,
            remote: None,
        };
        // ALLOC: the reply, at most MAX_REPLY_BYTES (the writer refuses past it).
        let mut out = Capped(Vec::new());
        let mut resp = Response::new(
            &mut out,
            &mut write_buf,
            method == Method::Head,
            Some("close"),
            None,
            None,
        );
        let handled = panic::catch_unwind(AssertUnwindSafe(|| {
            route.handler().handle(&mut req, &mut resp)
        }));
        drop(req);
        match handled {
            Err(_) => {
                if !resp.is_started() {
                    let e = RestError::exception(
                        500,
                        Exception::new("illegal_state_exception", "the handler panicked"),
                    );
                    let _ = resp.send_error(&e);
                }
            }
            Ok(Err(e)) if !resp.is_started() => {
                let _ = resp.send_error(&e);
            }
            Ok(Err(e)) => return Err(e),
            Ok(Ok(())) if !resp.is_started() => {
                let e = RestError::exception(
                    500,
                    Exception::new("illegal_state_exception", "the handler sent no response"),
                );
                let _ = resp.send_error(&e);
            }
            Ok(Ok(())) => {}
        }
        drop(resp);
        split(out.0)
    }
}

/// A reply's bytes, refused past [`MAX_REPLY_BYTES`].
struct Capped(Vec<u8>);

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.len().saturating_add(buf.len()) > MAX_REPLY_BYTES {
            return Err(io::Error::other(
                "the reply is larger than a local call keeps",
            ));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A request body held in memory.
struct Slice<'a> {
    data: &'a [u8],
    at: usize,
}

impl Source for Slice<'_> {
    fn buffered(&self) -> &[u8] {
        self.data.get(self.at..).unwrap_or_default()
    }

    fn consume(&mut self, n: usize) {
        self.at = self.at.saturating_add(n).min(self.data.len());
    }

    fn fill(&mut self) -> io::Result<usize> {
        Ok(0)
    }

    fn read_into(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.buffered().len().min(out.len());
        out[..n].copy_from_slice(&self.buffered()[..n]);
        self.consume(n);
        Ok(n)
    }
}

/// The status and body of the bytes a response wrote, a length-framed one.
fn split(mut wire: Vec<u8>) -> Result<Reply, RestError> {
    let unframed = || {
        RestError::exception(
            500,
            Exception::new(
                "illegal_state_exception",
                "the route answered with a stream",
            ),
        )
    };
    let end = wire
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(unframed)?;
    let head = std::str::from_utf8(&wire[..end]).map_err(|_| unframed())?;
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(unframed)?;
    if head
        .lines()
        .any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:"))
    {
        return Err(unframed());
    }
    Ok(Reply {
        status,
        // ALLOC: the reply's body, the reply already held, its head drained (at most MAX_REPLY_BYTES).
        body: {
            wire.drain(..end.saturating_add(4));
            wire
        },
    })
}
