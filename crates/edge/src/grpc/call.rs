//! One unary request on the loopback connection to the node's HTTP/1.1 listener.

use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method};
use tokio::io::AsyncWriteExt;

use super::status::{INTERNAL, RESOURCE_EXHAUSTED, Status, UNAVAILABLE};
use crate::preface::{self, Client, Transport};
use crate::stream::Shared;
use crate::translate::{self, Head, Refusal};
use crate::upstream::Response;

tokio::task_local! {
    /// The client of the gRPC call this task serves; its preface goes on every upstream request
    /// the call makes. Outside a call (a unit test) no preface is written.
    pub(crate) static CLIENT: Arc<Client>;
}

/// Per-call HTTP metadata. Verified identity travels in the authenticated preface.
pub(crate) struct Context<'a> {
    pub(crate) shared: &'a Shared,
    pub(crate) headers: &'a HeaderMap,
}

/// The answer: its REST status and body.
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) body: Bytes,
}

/// Sends `method target` with `body` (JSON when not empty) and reads the whole answer, which is
/// at most `max_message` bytes: a longer one is `RESOURCE_EXHAUSTED`, never buffered past it.
pub(crate) async fn unary(
    context: &Context<'_>,
    method: &str,
    target: &str,
    body: &[u8],
) -> Result<Answer, Status> {
    let shared = context.shared;
    let head = request_head(context, method, target, body.len())?;
    let client = CLIENT.try_with(Arc::clone).ok();
    if client.is_none() && shared.config.trusted_secret.is_some() {
        // A call outside its client's scope would reach the node unvouched.
        return Err(Status::new(INTERNAL, "the call lost its client"));
    }
    let connected = preface::connect(shared, client.as_deref(), Transport::Grpc).await;
    let Ok(socket) = connected else {
        return Err(Status::new(
            UNAVAILABLE,
            "the node's listener is not reachable",
        ));
    };
    let (rd, mut wr) = socket.into_split();
    let sent = async {
        wr.write_all(&head).await?;
        wr.write_all(body).await
    };
    sent.await
        .map_err(|_| Status::new(UNAVAILABLE, "the node's listener closed the connection"))?;
    let mut upstream = Response::new(rd, shared.config.stream_buffer);
    let mut head = upstream
        .head(false)
        .await
        .map_err(|_| Status::new(INTERNAL, "the node's answer is not valid HTTP"))?;
    let status = head.status.as_u16();
    let limit = shared.config.grpc_max_message;
    let mut out = BytesMut::new();
    while !head.bodyless() {
        match upstream.next(&mut head).await {
            Ok(Some(piece)) => {
                if out.len().saturating_add(piece.len()) > limit {
                    return Err(Status::new(
                        RESOURCE_EXHAUSTED,
                        // ALLOC: a status line or request head, bounded by the head limits (16 KiB).
                        format!("the answer is over the {limit} byte message limit"),
                    ));
                }
                // ALLOC: grows to at most `grpc_max_message`, charged to the request-body pool at start.
                out.extend_from_slice(&piece);
            }
            Ok(None) => break,
            Err(_) => return Err(Status::new(INTERNAL, "the node's answer ended early")),
        }
    }
    Ok(Answer {
        status,
        body: out.freeze(),
    })
}

fn request_head(
    context: &Context<'_>,
    method: &str,
    target: &str,
    length: usize,
) -> Result<BytesMut, Status> {
    let shared = context.shared;
    let method = Method::from_bytes(method.as_bytes())
        .map_err(|_| Status::new(INTERNAL, "invalid REST method"))?;
    // ALLOC: the upstream authority, at most one socket address.
    let authority = shared.config.upstream.to_string();
    let head = Head {
        method: &method,
        target,
        authority: Some(&authority),
        headers: context.headers,
        length: Some(
            u64::try_from(length)
                .map_err(|_| Status::new(RESOURCE_EXHAUSTED, "request length overflow"))?,
        ),
        // Framing is determined by the known Content-Length above.
        end_of_stream: false,
    };
    translate::write_head(
        &head,
        shared.config.max_initial_line,
        shared.config.max_header_bytes,
    )
    .map_err(|refusal| match refusal {
        Refusal::Malformed(reason) => Status::new(super::status::INVALID_ARGUMENT, reason),
        Refusal::TooLarge => Status::new(
            RESOURCE_EXHAUSTED,
            "REST request headers exceed the node limit",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EdgeConfig;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Semaphore;

    /// A node stand-in that reads one request head and writes `answer`, returning the head.
    async fn stub(answer: Vec<u8>) -> (Shared, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let mut config = EdgeConfig::new(listener.local_addr().expect("addr"), 16);
        config.grpc_max_message = 8;
        let shared = Shared {
            config,
            streams: Arc::new(Semaphore::new(1)),
            connections: Arc::new(Semaphore::new(1)),
        };
        let seen = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accepts");
            let mut buf = [0u8; 2048];
            let n = socket.read(&mut buf).await.expect("reads");
            socket.write_all(&answer).await.expect("writes");
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (shared, seen)
    }

    fn answer(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn identity_metadata_uses_the_shared_header_checks() {
        let (mut shared, _seen) = stub(answer("200 OK", "{}")).await;
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            http::HeaderValue::from_static("Basic dTpw"),
        );
        headers.insert("securitytenant", http::HeaderValue::from_static("private"));
        headers.insert("x-oss-client-dn", http::HeaderValue::from_static("forged"));
        headers.insert(
            "x-oss-client-addr",
            http::HeaderValue::from_static("10.0.0.1:1"),
        );
        headers.insert(
            "x-oss-client-secret",
            http::HeaderValue::from_static("forged-secret"),
        );
        let head = request_head(
            &Context {
                shared: &shared,
                headers: &headers,
            },
            "POST",
            "/docs/_search",
            2,
        )
        .expect("head");
        let head = String::from_utf8(head.to_vec()).expect("ASCII");
        assert!(head.contains("authorization: Basic dTpw\r\n"));
        assert!(head.contains("content-length: 2\r\n"));
        assert!(!head.contains("content-length: 999"));
        let empty = request_head(
            &Context {
                shared: &shared,
                headers: &headers,
            },
            "GET",
            "/_cluster/health",
            0,
        )
        .expect("empty head");
        assert!(
            String::from_utf8(empty.to_vec())
                .expect("ASCII")
                .contains("content-length: 0\r\n")
        );
        assert!(head.contains("securitytenant: private\r\n"));
        assert!(!head.contains("x-oss-client-"));
        shared.config.trusted_secret = Some(crate::config::Secret::new("verified-secret"));
        let head = request_head(
            &Context {
                shared: &shared,
                headers: &headers,
            },
            "POST",
            "/docs/_search",
            2,
        )
        .expect("trusted head");
        let head = String::from_utf8(head.to_vec()).expect("ASCII");
        assert!(!head.contains("x-oss-client-"));
        assert!(!head.contains("forged"));
        shared.config.max_header_bytes = 1;
        assert_eq!(
            request_head(
                &Context {
                    shared: &shared,
                    headers: &headers,
                },
                "POST",
                "/docs/_search",
                2
            )
            .expect_err("over node head limit")
            .code,
            RESOURCE_EXHAUSTED
        );
        headers.insert("te", http::HeaderValue::from_static("invalid"));
        assert_eq!(
            request_head(
                &Context {
                    shared: &shared,
                    headers: &headers,
                },
                "POST",
                "/docs/_search",
                2
            )
            .expect_err("invalid metadata")
            .code,
            super::super::status::INVALID_ARGUMENT
        );
    }

    #[tokio::test]
    async fn a_vouched_call_keeps_its_client_preface_and_http_credentials() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let mut config = EdgeConfig::new(listener.local_addr().expect("addr"), 16);
        config.trusted_secret = Some(crate::config::Secret::new("process-secret"));
        let shared = Shared {
            config,
            streams: Arc::new(Semaphore::new(1)),
            connections: Arc::new(Semaphore::new(1)),
        };
        let client = Arc::new(Client {
            peer: "203.0.113.7:4242".parse().expect("peer"),
            subject: Some(Arc::from("CN=alice,O=Example")),
            dn: true,
        });
        let expected = preface::encode(&client, Transport::Grpc, "process-secret").expect("fits");
        let seen = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accepts");
            let mut prefix = vec![0; expected.len()];
            socket.read_exact(&mut prefix).await.expect("preface");
            assert_eq!(prefix, expected);
            let mut head = Vec::new();
            loop {
                let mut piece = [0; 4096];
                let n = socket.read(&mut piece).await.expect("request");
                assert_ne!(n, 0, "request ended early");
                head.extend_from_slice(&piece[..n]);
                assert!(head.len() <= 4096, "test request bound");
                if let Some(end) = head.windows(4).position(|p| p == b"\r\n\r\n")
                    && head.len() >= end + 6
                {
                    break;
                }
            }
            socket
                .write_all(&answer("200 OK", "{}"))
                .await
                .expect("answer");
            String::from_utf8(head).expect("ASCII")
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            http::HeaderValue::from_static("Basic dTpw"),
        );
        headers.insert("securitytenant", http::HeaderValue::from_static("private"));
        for name in [
            "x-oss-client-dn",
            "x-oss-client-secret",
            "x-oss-client-addr",
        ] {
            headers.insert(name, http::HeaderValue::from_static("forged"));
        }
        let context = Context {
            shared: &shared,
            headers: &headers,
        };
        let got = CLIENT
            .scope(client, unary(&context, "POST", "/docs/_search", b"{}"))
            .await
            .expect("call");
        assert_eq!(got.status, 200);
        let head = seen.await.expect("upstream");
        assert!(
            head.starts_with("POST /docs/_search HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(head.contains("authorization: Basic dTpw\r\n"), "{head}");
        assert!(head.contains("securitytenant: private\r\n"), "{head}");
        assert!(
            !head.contains("x-oss-client-") && !head.contains("forged"),
            "{head}"
        );
        assert!(head.ends_with("\r\n\r\n{}"), "{head}");
    }

    #[tokio::test]
    async fn a_vouched_call_without_its_client_scope_fails_closed() {
        let (mut shared, seen) = stub(answer("200 OK", "{}")).await;
        shared.config.trusted_secret = Some(crate::config::Secret::new("process-secret"));
        let headers = HeaderMap::new();
        let status = unary(
            &Context {
                shared: &shared,
                headers: &headers,
            },
            "POST",
            "/docs/_search",
            b"{}",
        )
        .await
        .err()
        .expect("missing client refused");
        assert_eq!(status.code, INTERNAL);
        assert!(!seen.is_finished(), "unvouched request reached upstream");
        seen.abort();
    }

    #[tokio::test]
    async fn the_request_carries_its_body_and_the_answer_comes_back() {
        let (shared, seen) = stub(answer("200 OK", "12345678")).await;
        let got = unary(
            &Context {
                shared: &shared,
                headers: &HeaderMap::new(),
            },
            "POST",
            "/x",
            b"{}",
        )
        .await
        .expect("answer");
        assert_eq!((got.status, &got.body[..]), (200, &b"12345678"[..]));
        let head = seen.await.expect("joined");
        assert!(head.starts_with("POST /x HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("content-length: 2\r\n"), "{head}");
    }

    #[tokio::test]
    async fn an_answer_over_the_message_limit_is_refused() {
        let (shared, _seen) = stub(answer("200 OK", "123456789")).await;
        let refused = unary(
            &Context {
                shared: &shared,
                headers: &HeaderMap::new(),
            },
            "GET",
            "/x",
            b"",
        )
        .await;
        assert_eq!(refused.err().map(|s| s.code), Some(RESOURCE_EXHAUSTED));
    }

    #[tokio::test]
    async fn an_answer_without_a_body_ends_at_its_head() {
        let (shared, _seen) =
            stub(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n".to_vec()).await;
        let got = unary(
            &Context {
                shared: &shared,
                headers: &HeaderMap::new(),
            },
            "GET",
            "/x",
            b"",
        )
        .await
        .expect("answer");
        assert_eq!((got.status, got.body.len()), (204, 0));
    }
}
