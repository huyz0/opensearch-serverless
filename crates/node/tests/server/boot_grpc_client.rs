//! The HTTP/2 gRPC test client, including optional authorization metadata.
use super::base64_free;
use bytes::Bytes;
use oss_node::boot::Node;
use prost::Message;
use prost_reflect::DynamicMessage;
use serde_json::Value;

/// One unary call: `request` is protojson of `request_type`; the answer is protojson, or the
/// `grpc-status` and message.
pub(crate) fn grpc(
    node: &Node,
    path: &str,
    request_type: &str,
    response_type: &str,
    request: &Value,
) -> Result<Value, (u8, String)> {
    grpc_as(node, path, request_type, response_type, request, None)
}

pub(crate) fn grpc_as(
    node: &Node,
    path: &str,
    request_type: &str,
    response_type: &str,
    request: &Value,
    who: Option<&str>,
) -> Result<Value, (u8, String)> {
    let mut all = grpc_all(node, path, request_type, response_type, request, who)?;
    assert_eq!(all.len(), 1, "a unary call answers one message");
    Ok(all.remove(0))
}

/// As `grpc`, for a call that answers any number of messages.
pub(super) fn grpc_all(
    node: &Node,
    path: &str,
    request_type: &str,
    response_type: &str,
    request: &Value,
    who: Option<&str>,
) -> Result<Vec<Value>, (u8, String)> {
    let desc = oss_edge::proto_message(request_type);
    let msg = DynamicMessage::deserialize(desc, request).expect("protojson request");
    let encoded = msg.encode_to_vec();
    let mut framed = vec![0u8];
    framed.extend_from_slice(&u32::try_from(encoded.len()).expect("fits").to_be_bytes());
    framed.extend_from_slice(&encoded);
    let addr = node.grpc_addr().expect("a grpc listener");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (status, message, raw) = rt.block_on(async {
        let tcp = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connects");
        let (mut send, conn) = h2::client::handshake(tcp).await.expect("handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut request = http::Request::builder()
            .method("POST")
            .uri(format!("http://node{path}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers");
        if let Some(who) = who {
            request = request.header(
                "authorization",
                format!("Basic {}", base64_free::encode(who.as_bytes())),
            );
        }
        let request = request.body(()).expect("request");
        let (response, mut stream) = send.send_request(request, false).expect("sent");
        stream.send_data(Bytes::from(framed), true).expect("body");
        let response = response.await.expect("response");
        let text = |h: &http::HeaderMap, n: &str| {
            h.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned)
        };
        let mut status = text(response.headers(), "grpc-status");
        let mut message = text(response.headers(), "grpc-message");
        let mut body = response.into_body();
        let mut raw = Vec::new();
        while let Some(data) = body.data().await {
            let data = data.expect("data");
            body.flow_control()
                .release_capacity(data.len())
                .expect("credit");
            raw.extend_from_slice(&data);
        }
        if let Some(t) = body.trailers().await.expect("trailers") {
            status = text(&t, "grpc-status");
            message = text(&t, "grpc-message");
        }
        (status, message, raw)
    });
    let code: u8 = status.expect("a grpc-status").parse().expect("number");
    if code != 0 {
        return Err((code, message.unwrap_or_default()));
    }
    let mut messages = Vec::new();
    let mut rest = raw.as_slice();
    while let Some((head, tail)) = rest.split_at_checked(5) {
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let (body, after) = tail.split_at(len);
        let reply =
            DynamicMessage::decode(oss_edge::proto_message(response_type), body).expect("decodes");
        messages.push(serde_json::to_value(&reply).expect("protojson"));
        rest = after;
    }
    Ok(messages)
}
