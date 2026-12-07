//! The small replies and checks a connection's request loop shares: refusals, timeouts and
//! header tokens.

use std::io::{self, Write};

use crate::error::RestError;
use crate::guard::Denial;
use crate::response::{Length, Response};
use crate::timed::Timed;

pub(super) fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

pub(super) fn has_token(value: Option<&str>, token: &str) -> bool {
    value.is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
}

/// Sends a guard's or an authorizer's refusal. A refused request with a body
/// closes the connection, since the body is not read.
pub(super) fn deny(
    resp: &mut Response<'_>,
    denial: &Denial,
    wants_open: bool,
    has_body: bool,
) -> bool {
    let challenge = denial.challenge.map(|c| [("www-authenticate", c)]);
    let sent = resp
        .start(
            denial.status,
            Some(denial.content_type),
            Length::Known(denial.body.len() as u64),
            challenge.as_ref().map_or(&[], |c| c.as_slice()),
        )
        .and_then(|mut w| {
            w.write_all(denial.body.as_bytes())?;
            w.finish()
        });
    sent.is_ok() && wants_open && !has_body
}

/// Sends `e`; whether the connection stays open.
pub(super) fn refuse(
    resp: &mut Response<'_>,
    e: &RestError,
    wants_open: bool,
    body_unread: bool,
) -> bool {
    resp.send_error(e).is_ok() && wants_open && !body_unread && !e.closes_connection()
}

pub(super) fn stream_write(stream: &Timed<'_>, bytes: &[u8]) -> io::Result<()> {
    let mut s = stream;
    s.write_all(bytes)?;
    s.flush()
}
