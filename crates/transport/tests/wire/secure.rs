//! The channel seam (docs/specs/stock-transport-tls): a server and client
//! given a security wrap every socket, carry its headers on every request,
//! and refuse what its check refuses. The wrap here flips every byte, so a
//! frame that skipped it would not decode.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Instant;

use oss_mem::Pool;
use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::secure::{Authorize, ChannelSecurity, SecureRead, Secured, Security};

use crate::support::*;

const FLIP: u8 = 0x5a;
const HEADER: &str = "x-node";

struct Flipped(TcpStream);

impl Read for Flipped {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        for b in buf.iter_mut().take(n) {
            *b ^= FLIP;
        }
        Ok(n)
    }
}

impl SecureRead for Flipped {
    fn buffered(&self) -> bool {
        false
    }
}

impl Write for Flipped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let flipped: Vec<u8> = buf.iter().map(|b| b ^ FLIP).collect();
        self.0.write_all(&flipped)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Lets a request through only when it carries the node header.
struct NodeHeader;

impl Authorize for NodeHeader {
    fn check(&self, action: &str, headers: &[(String, String)]) -> Result<(), RemoteException> {
        if headers.iter().any(|(k, v)| k == HEADER && v == "yes") {
            Ok(())
        } else {
            Err(RemoteException::status(
                &format!("[{action}] needs the node header"),
                "FORBIDDEN",
            ))
        }
    }
}

struct Flip {
    headers: Vec<(String, String)>,
}

impl Flip {
    fn security(send_header: bool) -> Security {
        let headers = if send_header {
            vec![(HEADER.to_owned(), "yes".to_owned())]
        } else {
            Vec::new()
        };
        Security(Arc::new(Self { headers }))
    }

    fn wrap(stream: &TcpStream) -> io::Result<Secured> {
        Ok(Secured {
            read: Box::new(Flipped(stream.try_clone()?)),
            write: Box::new(Flipped(stream.try_clone()?)),
            authorize: Box::new(NodeHeader),
        })
    }
}

impl ChannelSecurity for Flip {
    fn accept(&self, stream: &TcpStream, _: Instant) -> io::Result<Secured> {
        Self::wrap(stream)
    }

    fn connect(&self, stream: &TcpStream, _: SocketAddr, _: Instant) -> io::Result<Secured> {
        Self::wrap(stream)
    }

    fn request_headers(&self) -> &[(String, String)] {
        &self.headers
    }
}

fn wrapped_server(budget: &oss_mem::MemoryBudget) -> oss_transport::server::Server {
    let mut config = config();
    config.security = Some(Flip::security(true));
    serve(config, budget, handlers(vec![]))
}

fn client(budget: &oss_mem::MemoryBudget, security: Option<Security>) -> Client {
    Client::new(
        ClientConfig {
            security,
            ..ClientConfig::default()
        },
        budget.clone(),
    )
}

#[test]
fn a_wrapped_client_and_server_answer_plain_and_compressed_calls() {
    let budget = budget();
    let server = wrapped_server(&budget);
    let client = client(&budget, Some(Flip::security(true)));
    let peer = peer(&server);
    assert_eq!(echo(&client, &peer, b"hello", false).unwrap(), b"hello");
    let big = vec![7u8; 600_000];
    assert_eq!(echo(&client, &peer, &big, true).unwrap(), big);
    assert_eq!(echo(&client, &peer, &big, false).unwrap(), big);
    assert_eq!(client.sockets(), 1, "the wrapped socket is reused");
    drop(client);
    assert!(eventually(|| server.channels() == 0));
    assert!(eventually(|| budget.in_use(Pool::Transport) == 0));
}

#[test]
fn a_client_without_the_wraps_header_is_refused_at_its_first_request() {
    let budget = budget();
    let server = wrapped_server(&budget);
    let client = client(&budget, Some(Flip::security(false)));
    let failure = remote(echo(&client, &peer(&server), b"x", false));
    let root = failure.root();
    assert_eq!(
        root.message.as_deref(),
        Some("[internal:transport/handshake] needs the node header"),
        "the check sees every request, the transport handshake first"
    );
    assert_eq!(failure.http_status(), 403);
}

#[test]
fn a_plain_client_cannot_talk_to_a_wrapped_server() {
    let budget = budget();
    let server = wrapped_server(&budget);
    let client = client(&budget, None);
    match echo(&client, &peer(&server), b"x", false) {
        Err(CallError::Remote(e)) => panic!("answered: {e:?}"),
        Err(_) => {}
        Ok(_) => panic!("a plain client was answered"),
    }
}
