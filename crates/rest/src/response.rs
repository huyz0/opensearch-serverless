//! Responses, streamed through one fixed buffer.
//!
//! A handler starts a response with its status, content type and length,
//! then writes the body through [`BodyWriter`], which implements
//! `std::io::Write`. Bytes collect in the worker's write buffer and go to
//! the socket each time it fills: as raw bytes under a `content-length`, or
//! as one HTTP chunk each when the length is not known in advance. Nothing
//! holds the whole body.
//!
//! The headers follow `DefaultRestChannel#sendResponse`
//! (server/src/main/java/org/opensearch/http/DefaultRestChannel.java at
//! huyz0/OpenSearch@49f238ed): `X-Opaque-Id` and `X-Request-Id` are echoed,
//! and a `HEAD` response carries the length a `GET` would when it is known.

use std::io::{self, Write};

use crate::error::RestError;
use crate::filter_path::Filter;
use crate::method::MethodSet;
use crate::response_parts::{Counter, Cursor, FixedStr, reason_phrase};

/// How the body's length is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    /// Exactly this many bytes, sent with `content-length`.
    Known(u64),
    /// Unknown in advance: sent chunked.
    Chunked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    NotStarted,
    Known(u64),
    Chunked,
    /// A body of unknown length to an HTTP/1.0 client: sent raw, ended by
    /// closing the connection.
    Unframed,
    Finished,
}

/// The JSON content type OpenSearch answers with.
pub const JSON: &str = "application/json; charset=UTF-8";

/// The response to one request.
pub struct Response<'a> {
    out: &'a mut dyn Write,
    buf: &'a mut [u8],
    len: usize,
    head_len: usize,
    /// The status of the head written, 0 before it is.
    status: u16,
    state: State,
    head_only: bool,
    http10: bool,
    connection: Option<&'static str>,
    echo: [(&'static str, Option<&'a str>); 3],
    /// What this request's store requests cost, when it asked.
    cost: Option<std::sync::Arc<dyn crate::cost::CostSession>>,
    /// The request's `filter_path`, applied to a JSON body that is not an error.
    filter: Option<Box<Filter>>,
    /// A `Warning` header value the router adds, such as a deprecated path's.
    warning: Option<&'static str>,
    /// What sees the body as the handler writes it, before the filter.
    tap: Option<Box<dyn crate::namespace::BodyTap>>,
}

impl std::fmt::Debug for Response<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// `name: value\r\n`, written piece by piece: no formatting machinery.
fn header_line(out: &mut impl Write, name: &str, value: &str) -> io::Result<()> {
    out.write_all(name.as_bytes())?;
    out.write_all(b": ")?;
    out.write_all(value.as_bytes())?;
    out.write_all(b"\r\n")
}

/// `n` in decimal, written at the end of `buf`; the digits are the result.
fn decimal(mut n: u64, buf: &mut [u8; 20]) -> &[u8] {
    let mut at = buf.len();
    loop {
        at = at.saturating_sub(1);
        buf[at] = b'0'.wrapping_add(u8::try_from(n % 10).unwrap_or(0));
        n /= 10;
        if n == 0 {
            break;
        }
    }
    &buf[at..]
}

/// `n` in lower-case hexadecimal, written at the end of `buf`.
fn hex(mut n: usize, buf: &mut [u8; 16]) -> &[u8] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut at = buf.len();
    loop {
        at = at.saturating_sub(1);
        buf[at] = DIGITS[n & 0xf];
        n >>= 4;
        if n == 0 {
            break;
        }
    }
    &buf[at..]
}

impl<'a> Response<'a> {
    pub(crate) fn new(
        out: &'a mut dyn Write,
        buf: &'a mut [u8],
        head_only: bool,
        connection: Option<&'static str>,
        opaque_id: Option<&'a str>,
        request_id: Option<&'a str>,
    ) -> Self {
        Self {
            out,
            buf,
            len: 0,
            head_len: 0,
            status: 0,
            state: State::NotStarted,
            head_only,
            http10: false,
            connection,
            echo: [
                ("x-opaque-id", opaque_id),
                ("x-request-id", request_id),
                ("traceparent", None),
            ],
            cost: None,
            filter: None,
            tap: None,
            warning: None,
        }
    }

    /// Answers with this `traceparent` (docs/specs/request-tracing).
    pub(crate) fn set_traceparent(&mut self, traceparent: Option<&'a str>) {
        self.echo[2].1 = traceparent;
    }

    /// Lets `tap` see the body as the handler writes it.
    pub(crate) fn set_tap(&mut self, tap: Box<dyn crate::namespace::BodyTap>) {
        self.tap = Some(tap);
    }

    /// Filters a JSON body that is not an error by `filter`.
    pub(crate) fn set_filter(&mut self, filter: Filter) {
        // ALLOC: once per request that names a filter_path.
        self.filter = Some(Box::new(filter));
    }

    /// Has the response head carry `value` as a `Warning` header.
    pub(crate) fn set_warning(&mut self, value: &'static str) {
        self.warning = Some(value);
    }

    /// Has the response head carry what `session` has counted when it is
    /// written.
    pub(crate) fn set_cost(&mut self, session: std::sync::Arc<dyn crate::cost::CostSession>) {
        self.cost = Some(session);
    }

    /// Leaves the cost header off: for a handler that writes its head
    /// before its work is done, where the number would be partial.
    pub fn without_cost_header(&mut self) {
        self.cost = None;
    }

    /// Marks the client as HTTP/1.0 or not; HTTP/1.0 cannot read a chunked
    /// body: one of unknown length is sent raw and the connection closes
    /// after it.
    pub(crate) fn set_http10(&mut self, http10: bool) {
        self.http10 = http10;
    }

    /// Whether the connection must close after this response.
    pub(crate) fn closes(&self) -> bool {
        self.connection == Some("close")
    }

    /// Sends the status line and headers and returns the body writer.
    /// `headers` are added as given. An echoed `X-Opaque-Id` or
    /// `X-Request-Id` longer than a quarter of the write buffer is left out,
    /// so the head always fits.
    pub fn start(
        &mut self,
        status: u16,
        content_type: Option<&str>,
        length: Length,
        headers: &[(&str, &str)],
    ) -> Result<BodyWriter<'_, 'a>, RestError> {
        self.start_with_length(status, content_type, Some(length), headers)
    }

    fn start_with_length(
        &mut self,
        status: u16,
        content_type: Option<&str>,
        length: Option<Length>,
        headers: &[(&str, &str)],
    ) -> Result<BodyWriter<'_, 'a>, RestError> {
        if self.state != State::NotStarted {
            return Err(RestError::from(io::Error::other(
                "the response already started",
            )));
        }
        let json = content_type.is_some_and(|c| c.starts_with("application/json"));
        if !json || self.head_only || length == Some(Length::Known(0)) {
            self.filter = None;
        }
        // A filtered body's length is known only once it is written.
        let length = if self.filter.is_some() {
            Some(Length::Chunked)
        } else {
            length
        };
        let unframed = length == Some(Length::Chunked) && self.http10;
        if unframed {
            self.connection = Some("close");
        }
        let max_echo = self.buf.len().checked_div(4).unwrap_or_default();
        let mut head = Cursor::new(&mut self.buf[..]);
        self.status = status;
        head.write_all(b"HTTP/1.1 ")?;
        head.write_all(decimal(u64::from(status), &mut [0; 20]))?;
        head.write_all(b" ")?;
        head.write_all(reason_phrase(status).as_bytes())?;
        head.write_all(b"\r\n")?;
        let echoed = self.echo.iter().filter_map(|(n, v)| v.map(|v| (n, v)));
        for (name, value) in echoed.filter(|(_, v)| v.len() <= max_echo) {
            header_line(&mut head, name, value)?;
        }
        for (name, value) in headers {
            header_line(&mut head, name, value)?;
        }
        if let Some(w) = self.warning {
            header_line(&mut head, "warning", w)?;
        }
        if let Some(cost) = &self.cost {
            write!(
                head,
                "x-opensearch-serverless-cost: {}\r\n",
                cost.header_value()
            )?;
        }
        if let Some(ct) = content_type {
            header_line(&mut head, "content-type", ct)?;
        }
        match length {
            Some(Length::Known(n)) => {
                head.write_all(b"content-length: ")?;
                head.write_all(decimal(n, &mut [0; 20]))?;
                head.write_all(b"\r\n")?;
            }
            Some(Length::Chunked) if !unframed => {
                head.write_all(b"transfer-encoding: chunked\r\n")?;
            }
            Some(Length::Chunked) | None => {}
        }
        if let Some(c) = self.connection {
            header_line(&mut head, "connection", c)?;
        }
        head.write_all(b"\r\n")?;
        self.len = head.pos;
        self.head_len = head.pos;
        self.state = match length {
            Some(Length::Known(n)) => State::Known(n),
            Some(Length::Chunked) if unframed => State::Unframed,
            Some(Length::Chunked) => State::Chunked,
            None => State::Known(0),
        };
        if self.head_only || length == Some(Length::Known(0)) {
            self.flush_raw()?;
        }
        Ok(BodyWriter { resp: self })
    }

    /// Sends a whole small body with its length.
    pub fn send(&mut self, status: u16, content_type: &str, body: &[u8]) -> Result<(), RestError> {
        let len = u64::try_from(body.len()).unwrap_or(u64::MAX);
        let mut w = self.start(status, Some(content_type), Length::Known(len), &[])?;
        w.write_all(body)?;
        w.finish()
    }

    /// Sends a HEAD response when the length of the GET representation is unknown.
    ///
    /// # Errors
    ///
    /// Returns an error for a non-HEAD request or when the response cannot be sent.
    pub fn send_head(&mut self, status: u16, content_type: &str) -> Result<(), RestError> {
        if !self.head_only {
            return Err(RestError::from(io::Error::other(
                "a response with unknown HEAD length requires a HEAD request",
            )));
        }
        self.start_with_length(status, Some(content_type), None, &[])?
            .finish()
    }

    /// Sends a small JSON error already serialized by another node or handler.
    /// The exception envelope is independent of the caller's response filter.
    ///
    /// # Errors
    ///
    /// The response has already started or the socket cannot be written.
    pub fn send_serialized_error(&mut self, status: u16, body: &[u8]) -> Result<(), RestError> {
        self.filter = None;
        self.send(status, JSON, body)
    }

    /// Sends `e` with its status, headers and body.
    pub fn send_error(&mut self, e: &RestError) -> Result<(), RestError> {
        if e.closes_connection() {
            self.connection = Some("close");
        }
        // Stock builds an error without the filter.
        self.filter = None;
        let mut counter = Counter(0);
        e.write_body(&mut counter)?;
        // ALLOC: none; the Allow value is written into a fixed array.
        let mut allow = FixedStr::<64>::default();
        e.allow()
            .write_joined(&mut allow, ",")
            .map_err(|_| io::Error::other("allow"))?;
        let allow_header = [("allow", allow.as_str())];
        let headers: &[(&str, &str)] = if e.allow() == MethodSet::EMPTY {
            &[]
        } else {
            &allow_header
        };
        let content_type = if e.is_empty() { None } else { Some(JSON) };
        let mut w = self.start(e.status(), content_type, Length::Known(counter.0), headers)?;
        e.write_body(&mut w)?;
        w.finish()
    }

    /// The status sent, or 0 while no head has been.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Whether the status line has been sent.
    pub fn is_started(&self) -> bool {
        self.state != State::NotStarted
    }

    /// Whether the response is complete.
    pub fn is_finished(&self) -> bool {
        self.state == State::Finished
    }

    fn flush_raw(&mut self) -> io::Result<()> {
        self.out.write_all(&self.buf[..self.len])?;
        self.len = 0;
        self.head_len = 0;
        Ok(())
    }

    /// Sends the buffered bytes: the head if still buffered, then the body
    /// bytes raw, or as one chunk.
    fn flush_body(&mut self) -> io::Result<()> {
        if self.head_only {
            // The head went out when the response started.
            self.len = 0;
            return Ok(());
        }
        let payload = self.len.saturating_sub(self.head_len);
        if self.state != State::Chunked || payload == 0 {
            return self.flush_raw();
        }
        self.out.write_all(&self.buf[..self.head_len])?;
        self.out.write_all(hex(payload, &mut [0; 16]))?;
        self.out.write_all(b"\r\n")?;
        self.out.write_all(&self.buf[self.head_len..self.len])?;
        self.len = 0;
        self.head_len = 0;
        self.out.write_all(b"\r\n")
    }

    fn write_body(&mut self, data: &[u8]) -> io::Result<usize> {
        if let State::Known(left) = self.state {
            let n = u64::try_from(data.len()).unwrap_or(u64::MAX);
            if n > left {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "body longer than its content-length",
                ));
            }
            self.state = State::Known(left.saturating_sub(n));
        }
        let mut rest = data;
        while !rest.is_empty() {
            if self.len == self.buf.len() {
                self.flush_body()?;
            }
            let room = self.buf.len().saturating_sub(self.len);
            let n = room.min(rest.len());
            let end = self.len.saturating_add(n);
            self.buf[self.len..end].copy_from_slice(&rest[..n]);
            self.len = end;
            rest = &rest[n..];
        }
        Ok(data.len())
    }

    fn finish(&mut self) -> Result<(), RestError> {
        match self.state {
            State::Known(0) => {}
            State::Known(_) => {
                return Err(RestError::from(io::Error::other(
                    "body shorter than its content-length",
                )));
            }
            State::Chunked => {
                self.flush_body()?;
                if !self.head_only {
                    self.out.write_all(b"0\r\n\r\n")?;
                }
            }
            State::Unframed => {}
            State::NotStarted | State::Finished => {
                return Err(RestError::from(io::Error::other(
                    "no response body to finish",
                )));
            }
        }
        self.flush_body()?;
        self.out.flush()?;
        self.state = State::Finished;
        Ok(())
    }
}

/// Writes a response body; see [`Response::start`].
pub struct BodyWriter<'r, 'a> {
    resp: &'r mut Response<'a>,
}

impl BodyWriter<'_, '_> {
    /// Sends what is buffered and ends the body. A known-length body must
    /// have been written in full.
    pub fn finish(self) -> Result<(), RestError> {
        if let Some(mut filter) = self.resp.filter.take() {
            filter.finish(&mut RawBody(self.resp))?;
        }
        self.resp.finish()
    }
}

impl Write for BodyWriter<'_, '_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let taken = match self.resp.filter.take() {
            None => self.resp.write_body(data)?,
            Some(mut filter) => {
                let fed = filter.feed(data, &mut RawBody(self.resp));
                self.resp.filter = Some(filter);
                fed.map(|()| data.len())?
            }
        };
        // The tap sees exactly the bytes taken, so a retried short write is seen once.
        if let Some(tap) = self.resp.tap.as_mut() {
            tap.feed(data.get(..taken).unwrap_or(data));
        }
        Ok(taken)
    }

    /// Sends the buffered bytes now, as one chunk when chunked.
    fn flush(&mut self) -> io::Result<()> {
        self.resp.flush_body()?;
        self.resp.out.flush()
    }
}

/// The body as written after the filter.
struct RawBody<'r, 'a>(&'r mut Response<'a>);

impl Write for RawBody<'_, '_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write_body(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "response_tests.rs"]
mod tests;
