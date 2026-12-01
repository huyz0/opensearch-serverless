//! One unary gRPC call on a ready HTTP/2 connection, under a deadline and a
//! bound on the bytes read.

use std::time::Duration;

use bytes::Bytes;
use h2::client::SendRequest;
use oss_ext::{CallError, Status, status_of};

use crate::wire::unframe;

fn unavailable(e: &h2::Error) -> CallError {
    CallError::unavailable(&e.to_string())
}

/// What a non-zero `grpc-status` stands for.
fn grpc_failure(code: &str, message: &str) -> CallError {
    match code {
        "4" => CallError::timeout(),
        "3" => CallError::from_status(Status::InvalidArgument, message.as_bytes()),
        "14" | "8" => CallError::unavailable(message),
        _ => CallError::malformed_because("the plugin answered a gRPC error"),
    }
}

/// The message a plugin answered to `path` for `body` (an already framed
/// request), at most `max_msg` bytes, or why not. The whole call, from
/// sending the request to reading the trailers, is cut off at `deadline`.
pub async fn unary(
    mut send: SendRequest<Bytes>,
    path: &str,
    body: Vec<u8>,
    max_msg: usize,
    deadline: Duration,
) -> Result<Vec<u8>, CallError> {
    tokio::time::timeout(deadline, exchange(&mut send, path, body, max_msg, deadline))
        .await
        .unwrap_or_else(|_| Err(CallError::timeout()))
}

async fn exchange(
    send: &mut SendRequest<Bytes>,
    path: &str,
    body: Vec<u8>,
    max_msg: usize,
    deadline: Duration,
) -> Result<Vec<u8>, CallError> {
    let request = http::Request::post(format!("http://plugin{path}"))
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("grpc-timeout", format!("{}m", deadline.as_millis()))
        .body(())
        .map_err(|_| CallError::malformed_because("the request is not well formed"))?;
    let (response, mut stream) = send
        .send_request(request, false)
        .map_err(|e| unavailable(&e))?;
    stream
        .send_data(Bytes::from(body), true)
        .map_err(|e| unavailable(&e))?;
    let response = response.await.map_err(|e| unavailable(&e))?;
    let (head, mut incoming) = response.into_parts();
    if head.status != http::StatusCode::OK {
        return Err(CallError::unavailable(
            "the plugin answered a non-200 status",
        ));
    }
    // The frame header and message, bounded: a peer cannot make this buffer
    // larger by sending more.
    let bound = max_msg.saturating_add(5);
    let mut message = Vec::new(); // ALLOC: at most `bound` bytes, the ceiling the caller reserved.
    while let Some(chunk) = incoming.data().await {
        let chunk = chunk.map_err(|e| unavailable(&e))?;
        if message.len().saturating_add(chunk.len()) > bound {
            return Err(CallError::malformed_because(
                "the answer is over its ceiling",
            ));
        }
        message.extend_from_slice(&chunk);
        let _ = incoming.flow_control().release_capacity(chunk.len());
    }
    let trailers = incoming.trailers().await.map_err(|e| unavailable(&e))?;
    // A trailers-only answer carries its status in the headers.
    let field = |name: &str| {
        trailers
            .as_ref()
            .and_then(|t| t.get(name))
            .or_else(|| head.headers.get(name))
            .and_then(|v| v.to_str().ok())
    };
    let status = field("grpc-status")
        .ok_or_else(|| CallError::malformed_because("the answer has no grpc-status"))?;
    if status != "0" {
        return Err(grpc_failure(status, field("grpc-message").unwrap_or("")));
    }
    unframe(&message, max_msg)
        .map(<[u8]>::to_vec)
        .map_err(|e| CallError::malformed_because(e.0))
}

/// The call's own failure for a `CallResponse` status other than success.
pub fn failure_of(status: u32, detail: &[u8]) -> CallError {
    let code = i32::try_from(status).map_or(i32::MIN, i32::wrapping_neg);
    match status_of(code) {
        Ok(Status::Ok) | Err(_) => CallError::malformed(code),
        Ok(s) => CallError::from_status(s, detail),
    }
}
