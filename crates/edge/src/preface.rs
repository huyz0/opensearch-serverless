//! The preface every upstream connection starts with: a PROXY protocol v2 header carrying the
//! client's address and, vouched for by the process secret, the verified certificate name and the
//! transport ([ADR 0140](../../../docs/adr/0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::stream::Shared;

/// The PROXY protocol v2 signature.
const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";
/// Version 2, command PROXY.
const PROXY: u8 = 0x21;
const TCP4: u8 = 0x11;
const TCP6: u8 = 0x21;
/// The type of the secret field.
const SECRET: u8 = 0xE0;
/// The type of the verified certificate name.
const SUBJECT: u8 = 0xE1;
/// The type of the transport byte.
const TRANSPORT: u8 = 0xE2;
/// The type of a verified certificate's whole subject DN, sent in place of [`SUBJECT`].
const SUBJECT_DN: u8 = 0xE3;
/// The most bytes a preface takes; a longer one is not sent. The largest the edge writes is
/// 16 + 36 (IPv6) + 3 + the secret + 3 + 512 (a DN) + 4 bytes.
pub(crate) const MAX_PREFACE: usize = 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How the client reached the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transport {
    /// HTTP/1.1 over TLS, copied through unread.
    Passthrough = 1,
    /// An HTTP/2 stream.
    H2 = 2,
    /// An HTTP/3 stream.
    H3 = 3,
    /// A gRPC call.
    Grpc = 4,
}

/// What the edge knows of a client connection.
#[derive(Debug, Clone)]
pub(crate) struct Client {
    /// The TCP or QUIC peer.
    pub(crate) peer: SocketAddr,
    /// The verified certificate name, when the client presented one.
    pub(crate) subject: Option<Arc<str>>,
    /// Whether `subject` is the whole subject DN rather than one attribute's value.
    pub(crate) dn: bool,
}

impl Client {
    /// A client at `peer` with no certificate.
    pub(crate) fn at(peer: SocketAddr) -> Self {
        Self {
            peer,
            subject: None,
            dn: false,
        }
    }
}

fn field(out: &mut Vec<u8>, kind: u8, value: &[u8]) -> Option<()> {
    let len = u16::try_from(value.len()).ok()?;
    out.push(kind);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Some(())
}

/// The preface for `client` over `transport`, vouched for by `secret`; `None` when it would pass
/// [`MAX_PREFACE`].
pub(crate) fn encode(client: &Client, transport: Transport, secret: &str) -> Option<Vec<u8>> {
    // ALLOC: one preface per upstream connection, at most MAX_PREFACE bytes.
    let mut out = Vec::with_capacity(MAX_PREFACE);
    out.extend_from_slice(&SIGNATURE);
    out.push(PROXY);
    let peer = client.peer.ip().to_canonical();
    out.push(if peer.is_ipv4() { TCP4 } else { TCP6 });
    out.extend_from_slice(&[0, 0]);
    match peer {
        IpAddr::V4(ip) => {
            out.extend_from_slice(&ip.octets());
            out.extend_from_slice(&[0; 4]);
        }
        IpAddr::V6(ip) => {
            out.extend_from_slice(&ip.octets());
            out.extend_from_slice(&[0; 16]);
        }
    }
    out.extend_from_slice(&client.peer.port().to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    field(&mut out, SECRET, secret.as_bytes())?;
    if let Some(subject) = &client.subject {
        let kind = if client.dn { SUBJECT_DN } else { SUBJECT };
        field(&mut out, kind, subject.as_bytes())?;
    }
    field(&mut out, TRANSPORT, &[transport as u8])?;
    if out.len() > MAX_PREFACE {
        return None;
    }
    let body = u16::try_from(out.len().checked_sub(16)?).ok()?;
    out[14..16].copy_from_slice(&body.to_be_bytes());
    Some(out)
}

/// A connection to the node's listener, its preface written first when the edge holds the
/// secret; a client the edge knows nothing of (`None`) gets no preface.
pub(crate) async fn connect(
    shared: &Shared,
    client: Option<&Client>,
    transport: Transport,
) -> std::io::Result<TcpStream> {
    let refused = || std::io::Error::other("no upstream connection");
    let connected =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(shared.config.upstream))
            .await
            .map_err(|_| refused())??;
    let _ = connected.set_nodelay(true);
    let mut socket = connected;
    if let (Some(client), Some(secret)) = (client, shared.config.trusted_secret.as_ref()) {
        let preface = encode(client, transport, secret.expose()).ok_or_else(refused)?;
        socket.write_all(&preface).await?;
    }
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preface_is_a_proxy_v2_header_with_the_secret_subject_and_transport() {
        let client = Client {
            peer: "203.0.113.7:4242".parse().expect("addr"),
            subject: Some(Arc::from("alice")),
            dn: false,
        };
        let p = encode(&client, Transport::Grpc, "sek").expect("fits");
        assert_eq!(&p[..12], &SIGNATURE);
        assert_eq!((p[12], p[13]), (PROXY, TCP4));
        assert_eq!(
            usize::from(u16::from_be_bytes([p[14], p[15]])),
            p.len() - 16
        );
        assert_eq!(&p[16..20], &[203, 0, 113, 7]);
        assert_eq!(&p[24..26], &4242u16.to_be_bytes());
        assert_eq!(&p[28..34], &[SECRET, 0, 3, b's', b'e', b'k']);
        assert_eq!(&p[34..42], &[SUBJECT, 0, 5, b'a', b'l', b'i', b'c', b'e']);
        assert_eq!(&p[42..], &[TRANSPORT, 0, 1, Transport::Grpc as u8]);
    }

    // docs/specs/security-parity AC-37
    #[test]
    fn a_whole_dn_travels_in_its_own_field_and_fits_the_bound() {
        let dn = "x".repeat(crate::subject_dn::MAX_DN_BYTES);
        let client = Client {
            peer: "[2001:db8::1]:65535".parse().expect("addr"),
            subject: Some(Arc::from(dn.as_str())),
            dn: true,
        };
        let secret = "s".repeat(64);
        let p = encode(&client, Transport::Grpc, &secret).expect("a largest DN fits");
        assert_eq!(p.len(), 16 + 36 + 3 + 64 + 3 + 512 + 4);
        let at = 16 + 36 + 3 + 64;
        assert_eq!(&p[at..at + 3], &[SUBJECT_DN, 2, 0]);
    }

    #[test]
    fn an_ipv6_peer_and_a_mapped_ipv4_peer_are_written_as_their_family() {
        let v6 = encode(
            &Client::at("[2001:db8::1]:80".parse().expect("addr")),
            Transport::H2,
            "s",
        )
        .expect("fits");
        assert_eq!(v6[13], TCP6);
        assert_eq!(v6[16], 0x20);
        let mapped = encode(
            &Client::at("[::ffff:192.0.2.1]:80".parse().expect("addr")),
            Transport::H3,
            "s",
        )
        .expect("fits");
        assert_eq!(mapped[13], TCP4);
        assert_eq!(&mapped[16..20], &[192, 0, 2, 1]);
    }

    #[test]
    fn a_preface_of_exactly_its_bound_is_sent() {
        let fixed = encode(
            &Client::at("192.0.2.1:1".parse().expect("addr")),
            Transport::H2,
            "s",
        )
        .expect("fits")
        .len();
        let client = Client {
            peer: "192.0.2.1:1".parse().expect("addr"),
            subject: Some(Arc::from("x".repeat(MAX_PREFACE - fixed - 3).as_str())),
            dn: false,
        };
        let p = encode(&client, Transport::H2, "s").expect("exactly the bound");
        assert_eq!(p.len(), MAX_PREFACE);
    }

    #[test]
    fn a_preface_past_its_bound_is_not_sent() {
        let client = Client {
            peer: "192.0.2.1:1".parse().expect("addr"),
            subject: Some(Arc::from("x".repeat(MAX_PREFACE).as_str())),
            dn: false,
        };
        assert!(encode(&client, Transport::H2, "s").is_none());
    }
}
