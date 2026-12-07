//! The edge's preface: a PROXY protocol v2 header at the start of a connection, carrying the
//! client's address and, vouched for by the process secret, the verified certificate name and the
//! transport ([ADR 0140](../../../docs/adr/0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)).

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::trusted::TrustedSecret;

const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";
const PROXY: u8 = 0x21;
const TCP4: u8 = 0x11;
const TCP6: u8 = 0x21;
const SECRET: u8 = 0xE0;
const SUBJECT: u8 = 0xE1;
const TRANSPORT: u8 = 0xE2;
/// A certificate's whole subject DN, in place of `SUBJECT` (ADR 0144).
const SUBJECT_DN: u8 = 0xE3;
/// The most bytes a preface takes, its fixed part included.
pub(crate) const MAX_PREFACE: usize = 1024;
/// The longest certificate attribute value the edge sends (ADR 0099).
const MAX_SUBJECT: usize = 128;
/// The longest whole subject DN the edge sends (ADR 0144).
const MAX_SUBJECT_DN: usize = 512;

/// How a client reached the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// HTTP/1.1 over TLS, copied through.
    Passthrough,
    /// An HTTP/2 stream.
    H2,
    /// An HTTP/3 stream.
    H3,
    /// A gRPC call.
    Grpc,
}

/// What the edge vouched for about a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EdgeFacts {
    pub(crate) addr: SocketAddr,
    pub(crate) subject: Option<Box<str>>,
    /// Whether `subject` is a whole subject DN rather than one attribute's value.
    pub(crate) subject_dn: bool,
    pub(crate) transport: Transport,
}

/// What the start of a connection held.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// A preface the secret vouched for.
    Vouched(EdgeFacts),
    /// No preface: these bytes, read already, begin the HTTP stream.
    Plain(Vec<u8>),
}

/// Reads the start of a connection from `src`. A preface that is malformed, past its bound or not
/// vouched for by `secret` is an error, and the connection closes.
pub(crate) fn read(src: &mut impl Read, secret: &TrustedSecret) -> io::Result<Start> {
    let mut fixed = [0u8; 16];
    let mut filled = 0;
    while filled < fixed.len() {
        let n = match src.read(&mut fixed[filled..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled = filled.saturating_add(n);
        let seen = filled.min(SIGNATURE.len());
        if fixed[..seen] != SIGNATURE[..seen] {
            // ALLOC: at most 16 bytes, once per connection.
            return Ok(Start::Plain(fixed[..filled].to_vec()));
        }
    }
    let len = usize::from(u16::from_be_bytes([fixed[14], fixed[15]]));
    if len > MAX_PREFACE.saturating_sub(fixed.len()) {
        return Err(bad());
    }
    let mut rest = [0u8; MAX_PREFACE];
    let rest = &mut rest[..len];
    src.read_exact(rest)?;
    parse(fixed[12], fixed[13], rest, secret).map(Start::Vouched)
}

/// The limits a preface is read under: the whole preface by `deadline`, each wait at most `poll`
/// so a shutdown is seen.
pub(crate) struct Limits<'a> {
    pub(crate) deadline: std::time::Instant,
    pub(crate) poll: std::time::Duration,
    pub(crate) shutdown: &'a std::sync::atomic::AtomicBool,
}

/// `stream` read under [`Limits`]: a read past the deadline, or once shutdown is set, fails, so a
/// client trickling bytes holds a worker no longer than a slow head does.
struct Bounded<'a> {
    stream: &'a std::net::TcpStream,
    limits: Limits<'a>,
}

impl Read for Bounded<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self
                .limits
                .shutdown
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let left = self
                .limits
                .deadline
                .saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.stream
                .set_read_timeout(Some(left.min(self.limits.poll)))?;
            match (&mut &*self.stream).read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                    ) => {}
                done => return done,
            }
        }
    }
}

/// The start of a new connection on `stream`: the edge's facts when a preface the secret vouched
/// for opens it, and the HTTP bytes read already, to put back. Without a secret nothing is read.
/// `Err` means the connection closes.
pub(crate) fn begin(
    stream: &std::net::TcpStream,
    secret: Option<&TrustedSecret>,
    limits: Limits<'_>,
) -> io::Result<(Option<std::sync::Arc<EdgeFacts>>, Vec<u8>)> {
    let Some(secret) = secret else {
        // ALLOC: an empty Vec allocates nothing.
        return Ok((None, Vec::new()));
    };
    let mut src = Bounded { stream, limits };
    Ok(match read(&mut src, secret)? {
        // ALLOC: one small struct per connection, shared by its requests; the empty Vec allocates nothing.
        Start::Vouched(facts) => (Some(std::sync::Arc::new(facts)), Vec::new()),
        Start::Plain(bytes) => (None, bytes),
    })
}

fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "a preface the edge did not vouch for",
    )
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    if bytes.len() < n {
        return Err(bad());
    }
    let (head, tail) = bytes.split_at(n);
    *bytes = tail;
    Ok(head)
}

fn port(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

/// The facts of a preface's variable part, `rest`, after its command and family bytes.
fn parse(
    command: u8,
    family: u8,
    mut rest: &[u8],
    secret: &TrustedSecret,
) -> io::Result<EdgeFacts> {
    if command != PROXY {
        return Err(bad());
    }
    let addr = match family {
        TCP4 => {
            let a = take(&mut rest, 12)?;
            let ip = Ipv4Addr::new(a[0], a[1], a[2], a[3]);
            SocketAddr::new(IpAddr::V4(ip), port(&a[8..10]))
        }
        TCP6 => {
            let a = take(&mut rest, 36)?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&a[..16]);
            SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port(&a[32..34]))
        }
        _ => return Err(bad()),
    };
    let (mut vouched, mut subject, mut transport) = (None, None, None);
    let mut subject_dn = false;
    while !rest.is_empty() {
        let kind = take(&mut rest, 1)?[0];
        let len = usize::from(port(take(&mut rest, 2)?));
        let value = take(&mut rest, len)?;
        let slot_taken = match kind {
            SECRET => vouched.replace(secret.matches_bytes(value)).is_some(),
            SUBJECT => subject.replace(value).is_some(),
            SUBJECT_DN => {
                subject_dn = true;
                subject.replace(value).is_some()
            }
            TRANSPORT => transport.replace(value).is_some(),
            _ => false,
        };
        if slot_taken {
            return Err(bad());
        }
    }
    if vouched != Some(true) {
        return Err(bad());
    }
    let transport = match transport {
        Some([1]) => Transport::Passthrough,
        Some([2]) => Transport::H2,
        Some([3]) => Transport::H3,
        Some([4]) => Transport::Grpc,
        _ => return Err(bad()),
    };
    let subject = match subject {
        None => None,
        Some(s)
            if !s.is_empty()
                && s.len()
                    <= if subject_dn {
                        MAX_SUBJECT_DN
                    } else {
                        MAX_SUBJECT
                    } =>
        {
            Some(
                std::str::from_utf8(s)
                    .ok()
                    .filter(|s| !s.chars().any(char::is_control))
                    .ok_or_else(bad)?
                    // ALLOC: one name per connection, at most MAX_SUBJECT_DN bytes.
                    .into(),
            )
        }
        Some(_) => return Err(bad()),
    };
    Ok(EdgeFacts {
        addr,
        subject,
        subject_dn,
        transport,
    })
}

#[cfg(test)]
#[path = "preface_tests.rs"]
mod tests;
