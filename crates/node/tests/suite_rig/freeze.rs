//! A TCP proxy a node's object-store traffic can be frozen on: while frozen
//! it holds every byte in both directions without closing a connection, so
//! the node sees a stall rather than an error, and when thawed it delivers
//! what it held in order. This is the stalled-process fault with the node's
//! own timers left running (docs/specs/frozen-node-suite).

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The most bytes a direction of one connection holds while frozen.
const CHUNK: usize = 16 * 1024;

/// A proxy to one upstream address, freezable.
pub struct Freezer {
    addr: SocketAddr,
    frozen: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    trigger: Arc<Trigger>,
}

/// A path that freezes the proxy when a PUT to it passes, before the PUT
/// goes on: none while unarmed.
type Trigger = Mutex<Option<String>>;

/// Whether `chunk` holds the request line of a PUT whose path contains
/// `marker`.
fn puts_to(chunk: &[u8], marker: &str) -> bool {
    let text = String::from_utf8_lossy(chunk);
    text.split("PUT /").skip(1).any(|rest| {
        rest.split(' ')
            .next()
            .is_some_and(|path| path.contains(marker))
    })
}

/// Copies `from` to `to` a chunk at a time, holding each chunk it has read
/// while `frozen`; a chunk that trips the armed `trigger` freezes first.
fn pump(
    mut from: TcpStream,
    mut to: TcpStream,
    frozen: &AtomicBool,
    stop: &AtomicBool,
    trigger: &Trigger,
) {
    let _ = from.set_read_timeout(Some(Duration::from_millis(20)));
    let mut buf = vec![0u8; CHUNK];
    while !stop.load(Ordering::Relaxed) {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let mut armed = trigger.lock().unwrap_or_else(PoisonError::into_inner);
                if armed.as_deref().is_some_and(|m| puts_to(&buf[..n], m)) {
                    frozen.store(true, Ordering::SeqCst);
                    *armed = None;
                }
                drop(armed);
                while frozen.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

impl Freezer {
    /// A proxy to `upstream` (`host:port`), listening on a free local port.
    pub fn start(upstream: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let addr = listener.local_addr().expect("an address");
        let frozen = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let trigger: Arc<Trigger> = Arc::new(Mutex::new(None));
        let t = Arc::clone(&trigger);
        let upstream = upstream.to_owned();
        let (f, s) = (Arc::clone(&frozen), Arc::clone(&stop));
        std::thread::spawn(move || {
            for client in listener.incoming() {
                if s.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(client) = client else { continue };
                let Ok(server) = TcpStream::connect(&upstream) else {
                    continue;
                };
                let (Ok(c2), Ok(s2)) = (client.try_clone(), server.try_clone()) else {
                    continue;
                };
                let (f1, s1, t1) = (Arc::clone(&f), Arc::clone(&s), Arc::clone(&t));
                std::thread::spawn(move || pump(client, server, &f1, &s1, &t1));
                let (f2, s2s, t2) = (Arc::clone(&f), Arc::clone(&s), Arc::clone(&t));
                std::thread::spawn(move || pump(s2, c2, &f2, &s2s, &t2));
            }
        });
        Self {
            addr,
            frozen,
            stop,
            trigger,
        }
    }

    /// The URL a client of the upstream uses to go through this proxy.
    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// From now on, holds every byte it reads.
    pub fn freeze(&self) {
        self.frozen.store(true, Ordering::Relaxed);
    }

    /// Delivers what is held and passes bytes on again.
    pub fn thaw(&self) {
        self.frozen.store(false, Ordering::Relaxed);
    }

    /// Freezes when the next PUT whose path contains `marker` passes, before
    /// the PUT goes on: what the node sent before it is delivered, the PUT
    /// and everything after it held.
    #[allow(dead_code)]
    pub fn freeze_on_put(&self, marker: &str) {
        *self.trigger.lock().unwrap_or_else(PoisonError::into_inner) = Some(marker.to_owned());
    }

    /// Whether it holds what it reads now.
    #[allow(dead_code)]
    pub fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::SeqCst)
    }
}

impl super::Cluster {
    /// Freezes the store traffic of the node in `slot` when its next PUT to
    /// a path containing `marker` passes (see [`Freezer::freeze_on_put`]).
    #[allow(dead_code)]
    pub fn freeze_on_put(&self, slot: usize, marker: &str) {
        self.freezer(slot).freeze_on_put(marker);
    }

    /// Whether the store traffic of the node in `slot` is frozen.
    #[allow(dead_code)]
    pub fn is_frozen(&self, slot: usize) -> bool {
        self.freezer(slot).is_frozen()
    }

    #[allow(dead_code)]
    fn freezer(&self, slot: usize) -> &Freezer {
        self.freezers[slot]
            .as_ref()
            .expect("the node was started behind a freezer")
    }
}

impl Drop for Freezer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the accept loop so it sees the flag.
        let _ = TcpStream::connect(self.addr);
    }
}
