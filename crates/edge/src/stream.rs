//! One HTTP/2 request stream, bridged to one HTTP/1.1 connection on the node's own listener.

use std::sync::Arc;

use bytes::Bytes;
use h2::server::SendResponse;
use h2::{Reason, RecvStream, SendStream};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::Semaphore;

use crate::config::EdgeConfig;
use crate::preface::{self, Client, Transport};
use crate::translate::{self, Head, Refusal};
use crate::upstream::Response as Upstream;

/// What every stream needs: the settings and the cap on streams in flight.
pub(crate) struct Shared {
    pub(crate) config: EdgeConfig,
    pub(crate) streams: Arc<Semaphore>,
    pub(crate) connections: Arc<Semaphore>,
}

fn status_only(respond: &mut SendResponse<Bytes>, status: StatusCode) {
    if let Ok(response) = Response::builder().status(status).body(()) {
        let _ = respond.send_response(response, true);
    }
}

/// Serves one stream to its end. A stream past `max_streams` is refused with `REFUSED_STREAM`.
pub(crate) async fn serve(
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    alt_svc: Option<HeaderValue>,
    shared: Arc<Shared>,
    client: Arc<Client>,
) {
    let Ok(_permit) = Arc::clone(&shared.streams).try_acquire_owned() else {
        respond.send_reset(Reason::REFUSED_STREAM);
        return;
    };
    let (parts, body) = request.into_parts();
    let length = match translate::declared_length(&parts.headers) {
        Ok(l) => l,
        Err(_) => return status_only(&mut respond, StatusCode::BAD_REQUEST),
    };
    let end_of_stream = body.is_end_stream();
    let target = parts.uri.path_and_query().map_or("", |p| p.as_str());
    let head = Head {
        method: &parts.method,
        target,
        authority: parts.uri.authority().map(http::uri::Authority::as_str),
        headers: &parts.headers,
        length,
        end_of_stream,
    };
    let bytes = match translate::write_head(
        &head,
        shared.config.max_initial_line,
        shared.config.max_header_bytes,
    ) {
        Ok(b) => b,
        Err(Refusal::Malformed(_)) => return status_only(&mut respond, StatusCode::BAD_REQUEST),
        Err(Refusal::TooLarge) => {
            return status_only(&mut respond, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
        }
    };
    let Ok(socket) = preface::connect(&shared, Some(&client), Transport::H2).await else {
        return status_only(&mut respond, StatusCode::BAD_GATEWAY);
    };
    let (rd, mut wr) = socket.into_split();
    if wr.write_all(&bytes).await.is_err() {
        return status_only(&mut respond, StatusCode::BAD_GATEWAY);
    }
    let head_request = parts.method == Method::HEAD;
    let mut down = std::pin::pin!(download(
        Upstream::new(rd, shared.config.stream_buffer),
        head_request,
        alt_svc,
        respond
    ));
    if end_of_stream {
        let _ = down.await;
        return;
    }
    let mut up = std::pin::pin!(upload(body, wr, length));
    tokio::select! {
        _ = &mut down => {}
        sent = &mut up => {
            // The write half stays open until the answer is in: closing it
            // would tell the node the client went while the request waits.
            if let Ok(_open) = sent {
                let _ = down.await;
            }
        }
    }
}

/// Copies the request body to the socket, returning credit to the client only as the socket takes the bytes.
async fn upload(
    mut body: RecvStream,
    mut wr: OwnedWriteHalf,
    length: Option<u64>,
) -> Result<OwnedWriteHalf, ()> {
    let mut sent: u64 = 0;
    while let Some(next) = body.data().await {
        let data = next.map_err(|_| ())?;
        let n = data.len();
        sent = sent.checked_add(n as u64).ok_or(())?;
        if length.is_some_and(|l| sent > l) {
            return Err(());
        }
        if length.is_none() && n > 0 {
            // ALLOC: one chunk-size line per DATA frame, a few bytes.
            wr.write_all(format!("{n:x}\r\n").as_bytes())
                .await
                .map_err(|_| ())?;
            wr.write_all(&data).await.map_err(|_| ())?;
            wr.write_all(b"\r\n").await.map_err(|_| ())?;
        } else {
            wr.write_all(&data).await.map_err(|_| ())?;
        }
        body.flow_control().release_capacity(n).map_err(|_| ())?;
    }
    if length.is_some_and(|l| sent != l) {
        return Err(());
    }
    if length.is_none() {
        wr.write_all(b"0\r\n\r\n").await.map_err(|_| ())?;
    }
    Ok(wr)
}

/// Reads the answer and sends it, a bounded piece at a time, within the client's window.
async fn download(
    mut upstream: Upstream<tokio::net::tcp::OwnedReadHalf>,
    head_request: bool,
    alt_svc: Option<HeaderValue>,
    mut respond: SendResponse<Bytes>,
) -> Result<(), ()> {
    // A client that resets its stream or closes its connection ends the
    // bridge here: dropping the loopback socket is what tells the node the
    // client went (docs/specs/search-tasks).
    let head = tokio::select! {
        head = upstream.head(head_request) => head,
        _ = std::future::poll_fn(|cx| respond.poll_reset(cx)) => return Err(()),
    };
    let mut head = match head {
        Ok(h) => h,
        Err(_) => {
            status_only(&mut respond, StatusCode::BAD_GATEWAY);
            return Err(());
        }
    };
    let mut response = Response::builder()
        .status(head.status)
        .body(())
        .map_err(|_| ())?;
    *response.headers_mut() = std::mem::take(&mut head.headers);
    if let Some(value) = alt_svc {
        response.headers_mut().insert(http::header::ALT_SVC, value);
    }
    let bodyless = head.bodyless();
    let mut send = respond.send_response(response, bodyless).map_err(|_| ())?;
    if bodyless {
        return Ok(());
    }
    loop {
        let next = tokio::select! {
            next = upstream.next(&mut head) => next,
            _ = std::future::poll_fn(|cx| send.poll_reset(cx)) => return Err(()),
        };
        match next {
            Ok(Some(piece)) => send_all(&mut send, piece).await?,
            Ok(None) => {
                send.send_data(Bytes::new(), true).map_err(|_| ())?;
                return Ok(());
            }
            Err(_) => {
                send.send_reset(Reason::INTERNAL_ERROR);
                return Err(());
            }
        }
    }
}

pub(crate) async fn send_all(send: &mut SendStream<Bytes>, mut data: Bytes) -> Result<(), ()> {
    while !data.is_empty() {
        send.reserve_capacity(data.len());
        let granted = std::future::poll_fn(|cx| send.poll_capacity(cx))
            .await
            .ok_or(())?
            .map_err(|_| ())?;
        if granted == 0 {
            continue;
        }
        let part = data.split_to(granted.min(data.len()));
        send.send_data(part, false).map_err(|_| ())?;
    }
    Ok(())
}
