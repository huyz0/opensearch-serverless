//! An LDAP directory on a loopback port that speaks the subset the node
//! uses and evaluates filters honestly, so an injected filter finds what it
//! would find on a real server.

use oss_node::security_ldap::ber::{
    ENUMERATED, INTEGER, SEQUENCE, children, element, int, octets, tlv, uint,
};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
pub struct Entry {
    pub dn: String,
    pub attrs: Vec<(String, Vec<String>)>,
}

pub fn entry(dn: &str, attrs: &[(&str, &[&str])]) -> Entry {
    Entry {
        dn: dn.to_owned(),
        attrs: attrs
            .iter()
            .map(|(n, v)| ((*n).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
            .collect(),
    }
}

#[derive(Default)]
pub struct Directory {
    pub entries: Mutex<Vec<Entry>>,
    /// DN to password.
    pub passwords: Mutex<Vec<(String, String)>>,
    pub connections: AtomicUsize,
    pub binds: AtomicUsize,
    pub delay: Mutex<Duration>,
    pub garbage: AtomicBool,
    /// Pad every search entry with this many bytes.
    pub pad: AtomicUsize,
    /// Send every answer a byte at a time, this many milliseconds apart.
    pub drip_ms: std::sync::atomic::AtomicU64,
    /// The TLS a StartTLS request raises the connection to; none refuses StartTLS.
    pub starttls: Mutex<Option<Arc<rustls::ServerConfig>>>,
    /// The result code a StartTLS request gets.
    pub starttls_code: std::sync::atomic::AtomicU32,
    /// Plain bytes sent right after a successful StartTLS answer.
    pub starttls_inject: AtomicBool,
    /// Every bind answers 51 (busy).
    pub busy: AtomicBool,
    /// Accept connections and never answer.
    pub mute: AtomicBool,
}

/// A stream the fake serves on: plain TCP, or TLS over it after StartTLS.
pub trait Stream: Read + Write {}

impl<T: Read + Write> Stream for T {}

/// What the request loop asks of the connection when it ends.
enum Next {
    Done,
    StartTls(Arc<rustls::ServerConfig>),
}

pub fn start(directory: &Arc<Directory>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("addr").port();
    let d = Arc::clone(directory);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            d.connections.fetch_add(1, Ordering::SeqCst);
            let d = Arc::clone(&d);
            std::thread::spawn(move || serve(&d, stream));
        }
    });
    port
}

fn read_message(stream: &mut dyn Stream) -> Option<Vec<u8>> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).ok()?;
    let mut all = head.to_vec();
    let len = if head[1] < 0x80 {
        usize::from(head[1])
    } else {
        let n = usize::from(head[1] & 0x7f);
        let mut lb = vec![0u8; n];
        stream.read_exact(&mut lb).ok()?;
        all.extend(&lb);
        lb.iter().fold(0usize, |a, b| (a << 8) | usize::from(*b))
    };
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).ok()?;
    all.extend(body);
    Some(all)
}

fn result(tag: u8, code: u32) -> Vec<u8> {
    let mut body = int(ENUMERATED, code);
    body.extend(octets(b""));
    body.extend(octets(b""));
    tlv(tag, &body)
}

fn message(id: u32, op: &[u8]) -> Vec<u8> {
    let mut body = int(INTEGER, id);
    body.extend_from_slice(op);
    tlv(SEQUENCE, &body)
}

fn matches(filter: &[u8], e: &Entry) -> bool {
    let f = element(filter).expect("filter");
    let value = |attr: &str| -> Vec<String> {
        if attr.eq_ignore_ascii_case("dn") {
            return vec![e.dn.clone()];
        }
        e.attrs
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(attr))
            .flat_map(|(_, v)| v.clone())
            .collect()
    };
    match f.tag {
        0xa0 => children(f.body)
            .expect("kids")
            .iter()
            .all(|c| matches(&whole(c), e)),
        0xa1 => children(f.body)
            .expect("kids")
            .iter()
            .any(|c| matches(&whole(c), e)),
        0xa2 => !matches(&whole(&children(f.body).expect("kids")[0]), e),
        0x87 => !value(std::str::from_utf8(f.body).expect("utf8")).is_empty(),
        0xa3 => {
            let kids = children(f.body).expect("kids");
            let attr = std::str::from_utf8(kids[0].body).expect("utf8");
            let want = std::str::from_utf8(kids[1].body).expect("utf8");
            value(attr).iter().any(|v| v.eq_ignore_ascii_case(want))
        }
        other => panic!("filter tag {other:#x}"),
    }
}

fn whole(e: &oss_node::security_ldap::ber::Element<'_>) -> Vec<u8> {
    tlv(e.tag, e.body)
}

fn send(d: &Directory, stream: &mut dyn Stream, bytes: &[u8]) {
    let drip = d.drip_ms.load(Ordering::SeqCst);
    if drip == 0 {
        let _ = stream.write_all(bytes);
        return;
    }
    for b in bytes {
        if stream.write_all(&[*b]).is_err() {
            return;
        }
        let _ = stream.flush();
        std::thread::sleep(Duration::from_millis(drip));
    }
}

fn serve(d: &Arc<Directory>, mut stream: TcpStream) {
    if d.mute.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(10));
        return;
    }
    if let Next::StartTls(config) = serve_on(d, &mut stream) {
        let Ok(conn) = rustls::ServerConnection::new(config) else {
            return;
        };
        let mut tls = rustls::StreamOwned::new(conn, stream);
        serve_on(d, &mut tls);
    }
}

fn serve_on(d: &Arc<Directory>, stream: &mut dyn Stream) -> Next {
    while let Some(raw) = read_message(stream) {
        let delay = *d.delay.lock().expect("lock");
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        if d.garbage.load(Ordering::SeqCst) {
            let _ = stream.write_all(b"\xff\xff\xff not ldap");
            return Next::Done;
        }
        let m = element(&raw).expect("message");
        let kids = children(m.body).expect("kids");
        let id = uint(kids[0].body).expect("id");
        let op = &kids[1];
        match op.tag {
            0x60 => {
                d.binds.fetch_add(1, Ordering::SeqCst);
                let parts = children(op.body).expect("bind");
                let dn = String::from_utf8_lossy(parts[1].body).into_owned();
                let pw = String::from_utf8_lossy(parts[2].body).into_owned();
                // An empty password is an anonymous bind, which succeeds, as on a real server.
                if d.busy.load(Ordering::SeqCst) {
                    send(d, stream, &message(id, &result(0x61, 51)));
                    continue;
                }
                let ok = pw.is_empty()
                    || d.passwords
                        .lock()
                        .expect("lock")
                        .iter()
                        .any(|(u, p)| *u == dn && *p == pw);
                send(
                    d,
                    stream,
                    &message(id, &result(0x61, if ok { 0 } else { 49 })),
                );
            }
            0x63 => {
                let parts = children(op.body).expect("search");
                let limit = uint(parts[3].body).expect("limit");
                let filter = whole(&parts[6]);
                let entries = d.entries.lock().expect("lock").clone();
                let mut code = 0;
                for (sent, e) in entries.iter().filter(|e| matches(&filter, e)).enumerate() {
                    if limit != 0 && u32::try_from(sent).is_ok_and(|n| n >= limit) {
                        code = 4;
                        break;
                    }
                    let mut attrs = Vec::new();
                    for (name, values) in &e.attrs {
                        let vals: Vec<u8> =
                            values.iter().flat_map(|v| octets(v.as_bytes())).collect();
                        let mut a = octets(name.as_bytes());
                        a.extend(tlv(0x31, &vals));
                        attrs.extend(tlv(SEQUENCE, &a));
                    }
                    let pad = d.pad.load(Ordering::SeqCst);
                    if pad > 0 {
                        let mut a = octets(b"description");
                        a.extend(tlv(0x31, &octets(&vec![b'x'; pad])));
                        attrs.extend(tlv(SEQUENCE, &a));
                    }
                    let mut body = octets(e.dn.as_bytes());
                    body.extend(tlv(SEQUENCE, &attrs));
                    send(d, stream, &message(id, &tlv(0x64, &body)));
                }
                send(d, stream, &message(id, &result(0x65, code)));
            }
            0x77 => {
                let code = d.starttls_code.load(Ordering::SeqCst);
                let config = d.starttls.lock().expect("lock").clone();
                let code = if config.is_some() { code } else { 2 };
                let mut body = result(0x78, code)[2..].to_vec();
                body.extend(tlv(0x8a, b"1.3.6.1.4.1.1466.20037"));
                send(d, stream, &message(id, &tlv(0x78, &body)));
                if d.starttls_inject.load(Ordering::SeqCst) {
                    send(d, stream, &message(99, &result(0x61, 0)));
                }
                if let (0, Some(config)) = (code, config) {
                    return Next::StartTls(config);
                }
            }
            0x42 => return Next::Done,
            other => panic!("operation {other:#x}"),
        }
    }
    Next::Done
}
