//! A plugin server for the tests: one misbehaviour per server.

#![allow(dead_code, missing_docs)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call_response, encode_describe_response, frame,
    parse_call_request,
};
use tokio::net::UnixListener;

#[derive(Clone, Copy, Debug)]
pub enum Behaviour {
    /// Answers `<point>:<input>` and a manifest.
    Answer,
    /// Answers after this long.
    Slow(Duration),
    /// Reads the request and never answers.
    Hang,
    /// Closes the connection at the first request.
    Drop,
    /// Closes the first connection at its first request; later ones answer.
    DropFirstConnection,
    /// Answers a frame whose message is not a `CallResponse`.
    Malformed,
    /// Answers an output this many bytes over what the caller allows.
    Over(usize),
    /// Answers the plugin's own refusal of the input.
    Refuses,
    /// Describes itself with a manifest of this many bytes.
    Manifest(usize),
    /// Answers a gRPC error with this status code and message, with no body.
    GrpcError(u8, &'static str),
    /// Answers a message exactly as long as the caller's bound allows.
    ExactBound,
}

pub struct TestServer {
    pub path: PathBuf,
    pub connections: Arc<AtomicUsize>,
}

static N: AtomicUsize = AtomicUsize::new(0);

pub fn socket_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "oss-grpc-{tag}-{}-{}.sock",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ))
}

impl TestServer {
    pub fn start(behaviour: Behaviour) -> Self {
        let path = socket_path("srv");
        let _ = std::fs::remove_file(&path);
        let connections = Arc::new(AtomicUsize::new(0));
        let (p, c) = (path.clone(), connections.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                let listener = UnixListener::bind(&p).expect("bind");
                ready_tx.send(()).expect("ready");
                loop {
                    let (stream, _) = listener.accept().await.expect("accept");
                    let nth = c.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(serve(stream, behaviour, nth));
                }
            });
        });
        ready_rx.recv().expect("server up");
        Self { path, connections }
    }
}

async fn serve(stream: tokio::net::UnixStream, behaviour: Behaviour, nth: usize) {
    let mut conn = match h2::server::handshake(stream).await {
        Ok(c) => c,
        Err(_) => return,
    };
    while let Some(Ok((request, respond))) = conn.accept().await {
        if matches!(behaviour, Behaviour::Drop)
            || matches!(behaviour, Behaviour::DropFirstConnection) && nth == 0
        {
            return; // the connection is dropped with the request unanswered
        }
        tokio::spawn(handle(request, respond, behaviour));
    }
}

async fn handle(
    request: http::Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    behaviour: Behaviour,
) {
    let path = request.uri().path().to_owned();
    let mut body = request.into_body();
    let mut received = Vec::new();
    while let Some(Ok(chunk)) = body.data().await {
        let _ = body.flow_control().release_capacity(chunk.len());
        received.extend_from_slice(&chunk);
    }
    let message: &[u8] = received.get(5..).unwrap_or(&[]);
    if let Behaviour::GrpcError(code, message) = behaviour {
        let response = http::Response::builder()
            .status(200)
            .header("content-type", "application/grpc")
            .header("grpc-status", code.to_string())
            .header("grpc-message", message)
            .body(())
            .expect("response");
        let _ = respond.send_response(response, true);
        return;
    }
    let answer = match (&path[..], behaviour) {
        (_, Behaviour::Hang) => std::future::pending().await,
        (_, Behaviour::Slow(d)) => {
            tokio::time::sleep(d).await;
            reply(&path, message, 0)
        }
        (_, Behaviour::Malformed) => vec![0x0a, 0x7f],
        (_, Behaviour::Over(extra)) => {
            let max = parse_call_request(message, usize::MAX).map_or(0, |r| r.max_out);
            encode_call_response(0, &vec![b'x'; max.saturating_add(extra)], b"")
        }
        (_, Behaviour::Manifest(n)) if path == DESCRIBE_PATH => {
            encode_describe_response(&vec![b'm'; n])
        }
        (_, Behaviour::ExactBound) if path == CALL_PATH => {
            let max = parse_call_request(message, usize::MAX).map_or(0, |r| r.max_out);
            // A message of exactly `max_out + RESPONSE_OVERHEAD` bytes: a success
            // whose detail is padding, sized so the encoded message is that long.
            let want = max.saturating_add(oss_ext_grpc::wire::RESPONSE_OVERHEAD);
            let pad = (0..=want)
                .rev()
                .find(|p| encode_call_response(0, b"", &vec![b'p'; *p]).len() == want)
                .expect("a padding that makes the message exactly that long");
            encode_call_response(0, b"", &vec![b'p'; pad])
        }
        (_, Behaviour::Refuses) => encode_call_response(2, b"", b"bad input"),
        _ => reply(&path, message, 0),
    };
    let response = http::Response::builder()
        .status(200)
        .header("content-type", "application/grpc")
        .body(())
        .expect("response");
    let Ok(mut send) = respond.send_response(response, false) else {
        return;
    };
    let _ = send.send_data(Bytes::from(frame(&answer)), false);
    let mut trailers = http::HeaderMap::new();
    trailers.insert("grpc-status", "0".parse().expect("value"));
    let _ = send.send_trailers(trailers);
}

fn reply(path: &str, message: &[u8], status: u32) -> Vec<u8> {
    if path == DESCRIBE_PATH {
        return encode_describe_response(br#"{"id":"test"}"#);
    }
    assert_eq!(path, CALL_PATH);
    let r = parse_call_request(message, usize::MAX).expect("a well-formed request");
    let mut out = format!("{}:", r.point).into_bytes();
    out.extend_from_slice(r.input);
    encode_call_response(status, &out, b"")
}
