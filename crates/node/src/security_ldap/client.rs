//! One bounded LDAP exchange: connect, bind, search, drop
//! ([ADR 0094](../../../../docs/adr/0094-ldap-authentication-is-a-bounded-native-bind-and-search.md)).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use super::ber::{ENUMERATED, INTEGER, SEQUENCE, children, element, int, octets, tlv, uint};

/// The deadline for a whole login.
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// The most bytes read from the directory in one login.
pub const MAX_ANSWER_BYTES: usize = 64 * 1024;

const BIND_REQUEST: u8 = 0x60;
const BIND_RESPONSE: u8 = 0x61;
const SEARCH_REQUEST: u8 = 0x63;
const SEARCH_ENTRY: u8 = 0x64;
const SEARCH_DONE: u8 = 0x65;
const SIZE_LIMIT_EXCEEDED: u32 = 4;

/// A TCP stream whose every read and write is bounded by one deadline, so a
/// server that sends a byte at a time cannot outlast it.
pub struct Timed {
    tcp: TcpStream,
    deadline: Instant,
}

impl Timed {
    fn arm(&self) -> std::io::Result<()> {
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
        self.tcp.set_read_timeout(Some(left))?;
        self.tcp.set_write_timeout(Some(left))
    }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.arm()?;
        self.tcp.read(buf)
    }
}

impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.arm()?;
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

trait Wire: Read + Write {}

impl Wire for Timed {}

impl Wire for StreamOwned<ClientConnection, Timed> {}

/// An entry of a search: its DN and its attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The distinguished name.
    pub dn: String,
    /// Attribute names (as sent) and their values.
    pub attributes: Vec<(String, Vec<String>)>,
}

impl Entry {
    /// The first value of `name`, compared without regard to case.
    #[must_use]
    pub fn first(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.first())
            .map(String::as_str)
    }
}

/// A directory address: `ldap://` or `ldaps://`, a host and a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// Whether the connection is TLS.
    pub tls: bool,
    /// The host.
    pub host: String,
    /// The port.
    pub port: u16,
}

impl Address {
    /// Reads `url`; `ldap://` is only for a loopback host.
    ///
    /// # Errors
    ///
    /// A message naming what is wrong.
    pub fn parse(url: &str) -> Result<Self, String> {
        let (tls, rest) = if let Some(rest) = url.strip_prefix("ldaps://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("ldap://") {
            (false, rest)
        } else {
            return Err(
                "OSS_SECURITY_LDAP_URL is ldaps://host[:port], or ldap:// to loopback".to_owned(),
            );
        };
        let rest = rest.trim_end_matches('/');
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (
                h,
                p.parse::<u16>().map_err(|_| {
                    "OSS_SECURITY_LDAP_URL has a port that is not a number".to_owned()
                })?,
            ),
            _ => (rest, if tls { 636 } else { 389 }),
        };
        let host = host.trim_matches(['[', ']']);
        if host.is_empty() || host.contains(['/', '@', ' ']) {
            return Err("OSS_SECURITY_LDAP_URL names no host".to_owned());
        }
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !tls && !loopback {
            return Err(
                "OSS_SECURITY_LDAP_URL: ldap:// is for loopback only; use ldaps://".to_owned(),
            );
        }
        Ok(Self {
            tls,
            // ALLOC: one address, once, at start.
            host: host.to_owned(),
            port,
        })
    }
}

/// The TLS settings for `ldaps://`: the public web roots, and the operator's
/// own certificate authorities.
#[must_use]
pub fn tls_config(
    extra: &[rustls::pki_types::CertificateDer<'static>],
) -> Option<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in extra {
        roots.add(der.clone()).ok()?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(Arc::new(config))
}

/// A connection with a deadline and an answer budget.
pub struct Session {
    wire: Box<dyn Wire>,
    read: usize,
    next_id: u32,
}

impl Session {
    /// Connects to `address`, all within [`TIMEOUT`]: the name is resolved
    /// off this thread and given what is left of the time, a plain
    /// connection only to a loopback address, and every read and write
    /// after it is bounded by the same deadline.
    pub fn connect(address: &Address, tls: Option<&Arc<ClientConfig>>) -> Option<Self> {
        let deadline = Instant::now().checked_add(TIMEOUT)?;
        let left = || deadline.checked_duration_since(Instant::now());
        let targets = resolve(&address.host, address.port, left()?)?;
        let tcp = targets
            .iter()
            .filter(|t| address.tls || t.ip().is_loopback())
            .find_map(|t| {
                TcpStream::connect_timeout(t, left()?.max(Duration::from_millis(1))).ok()
            })?;
        tcp.set_nodelay(true).ok()?;
        let timed = Timed { tcp, deadline };
        let wire: Box<dyn Wire> = if address.tls {
            let name = ServerName::try_from(address.host.clone()).ok()?;
            let conn = ClientConnection::new(Arc::clone(tls?), name).ok()?;
            Box::new(StreamOwned::new(conn, timed))
        } else {
            Box::new(timed)
        };
        Some(Self {
            wire,
            read: 0,
            next_id: 1,
        })
    }

    fn send(&mut self, op: &[u8]) -> Option<u32> {
        let id = self.next_id;
        self.next_id = id.checked_add(1)?;
        let mut body = int(INTEGER, id);
        body.extend_from_slice(op);
        self.wire.write_all(&tlv(SEQUENCE, &body)).ok()?;
        self.wire.flush().ok()?;
        Some(id)
    }

    fn take(&mut self, n: usize) -> Option<Vec<u8>> {
        self.read = self.read.checked_add(n)?;
        if self.read > MAX_ANSWER_BYTES {
            return None;
        }
        // ALLOC: at most MAX_ANSWER_BYTES a login, counted before the read.
        let mut buf = vec![0u8; n];
        self.wire.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    /// The next message: its id and its protocol operation.
    fn message(&mut self) -> Option<(u32, u8, Vec<u8>)> {
        let mut head = self.take(2)?;
        if head[0] != SEQUENCE {
            return None;
        }
        if head[1] >= 0x80 {
            let n = usize::from(head[1] & 0x7f);
            if n == 0 || n > 3 {
                return None;
            }
            head.extend(self.take(n)?);
        }
        let len = element_len(&head)?;
        head.extend(self.take(len)?);
        let message = element(&head)?;
        let parts = children(message.body)?;
        let id = parts
            .first()
            .filter(|e| e.tag == INTEGER)
            .and_then(|e| uint(e.body))?;
        let op = parts.get(1)?;
        // Controls after the operation are ignored.
        // ALLOC: one operation, bounded by the 64 KiB answer budget.
        Some((id, op.tag, op.body.to_vec()))
    }

    /// A simple bind; true only for result code `success`.
    pub fn bind(&mut self, dn: &str, password: &str) -> bool {
        let mut body = int(INTEGER, 3);
        body.extend(octets(dn.as_bytes()));
        body.extend(tlv(0x80, password.as_bytes()));
        let Some(id) = self.send(&tlv(BIND_REQUEST, &body)) else {
            return false;
        };
        match self.message() {
            Some((got, BIND_RESPONSE, op)) if got == id => {
                matches!(result_code(&op), Some(0))
            }
            _ => false,
        }
    }

    /// A subtree search for `filter` under `base`, asking for `attributes`
    /// and at most `limit` entries. `None` on any error or any answer outside
    /// the subset (a referral included); a directory that stops at `limit`
    /// (result 4) gives what it sent.
    pub fn search(
        &mut self,
        base: &str,
        filter: &[u8],
        attributes: &[&str],
        limit: u32,
    ) -> Option<Vec<Entry>> {
        let mut body = octets(base.as_bytes());
        body.extend(int(ENUMERATED, 2));
        body.extend(int(ENUMERATED, 0));
        body.extend(int(INTEGER, limit));
        body.extend(int(INTEGER, u32::try_from(TIMEOUT.as_secs()).unwrap_or(5)));
        body.extend(tlv(0x01, &[0]));
        body.extend_from_slice(filter);
        let wanted: Vec<u8> = attributes
            .iter()
            .flat_map(|a| octets(a.as_bytes()))
            .collect();
        body.extend(tlv(SEQUENCE, &wanted));
        let id = self.send(&tlv(SEARCH_REQUEST, &body))?;
        // ALLOC: the entries of one answer, bounded by its 64 KiB.
        let mut entries = Vec::new();
        loop {
            let (got, tag, op) = self.message()?;
            if got != id {
                return None;
            }
            match tag {
                SEARCH_ENTRY => entries.push(entry(&op)?),
                SEARCH_DONE => {
                    return match result_code(&op)? {
                        0 => Some(entries),
                        SIZE_LIMIT_EXCEEDED => Some(entries),
                        _ => None,
                    };
                }
                _ => return None,
            }
        }
    }
}

/// The content length of the element whose head is `head`.
fn element_len(head: &[u8]) -> Option<usize> {
    let first = *head.get(1)?;
    if first < 0x80 {
        return Some(usize::from(first));
    }
    let n = usize::from(first & 0x7f);
    head.get(2..2usize.checked_add(n)?)?
        .iter()
        .try_fold(0usize, |acc, b| {
            acc.checked_mul(256)?.checked_add(usize::from(*b))
        })
}

fn result_code(op: &[u8]) -> Option<u32> {
    let first = element(op)?;
    (first.tag == ENUMERATED)
        .then(|| uint(first.body))
        .flatten()
}

fn text(e: &super::ber::Element<'_>) -> Option<String> {
    (e.tag == super::ber::OCTET)
        .then(|| String::from_utf8(e.body.to_vec()).ok())
        .flatten()
}

fn entry(op: &[u8]) -> Option<Entry> {
    let parts = children(op)?;
    let dn = text(parts.first()?)?;
    let list = parts.get(1).filter(|e| e.tag == SEQUENCE)?;
    // ALLOC: the attributes of one entry, bounded by the answer budget.
    let mut attributes = Vec::new();
    for attr in children(list.body)? {
        let pair = children(attr.body)?;
        let name = text(pair.first()?)?;
        let values = pair.get(1).filter(|e| e.tag == super::ber::SET)?;
        let values: Option<Vec<String>> = children(values.body)?.iter().map(text).collect();
        attributes.push((name, values?));
    }
    Some(Entry { dn, attributes })
}

/// The addresses of `host`, looked up on a thread that is given up on after
/// `within`; an address literal is not looked up.
fn resolve(host: &str, port: u16, within: Duration) -> Option<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Some(vec![SocketAddr::new(ip, port)]);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let name = host.to_owned();
    std::thread::Builder::new()
        .name("oss-ldap-resolve".to_owned())
        .spawn(move || {
            let _ = tx.send(
                (name.as_str(), port)
                    .to_socket_addrs()
                    .map(Iterator::collect),
            );
        })
        .ok()?;
    rx.recv_timeout(within).ok()?.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-complete AC-37
    #[test]
    fn plain_ldap_is_loopback_only() {
        for ok in [
            "ldap://127.0.0.1:3389",
            "ldap://localhost",
            "ldap://[::1]:389/",
            "ldaps://dir.example.org",
        ] {
            assert!(Address::parse(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            Address::parse("ldaps://dir.example.org").expect("ok").port,
            636
        );
        assert_eq!(Address::parse("ldap://localhost").expect("ok").port, 389);
        assert_eq!(Address::parse("ldaps://dir:1636").expect("ok").port, 1636);
        for bad in [
            "ldap://dir.example.org",
            "ldap://10.0.0.5:389",
            "http://localhost",
            "ldaps://",
            "ldaps://user@host",
            "ldaps://host:port",
            "dir.example.org",
        ] {
            assert!(Address::parse(bad).is_err(), "{bad}");
        }
    }
}
