//! Whether the client of the request a thread is serving has gone: a write
//! that waits for something (a new shard owner) stops waiting for a client
//! that is not there to read the answer.
//!
//! The connection loop notes its stream for the thread while it serves
//! requests; a handler asks [`current`] on its own thread, hands the
//! [`Peer`] to the threads it fans out to, and calls [`Peer::gone`] between
//! waits, and a sweep that cancels the search of a client that went. A check
//! is one non-blocking peek, no request.

use std::cell::RefCell;
use std::net::TcpStream;
use std::sync::{Arc, Mutex, PoisonError};

thread_local! {
    static CURRENT: RefCell<Option<Peer>> = const { RefCell::new(None) };
}

/// The connection the request being served came in on. On Unix the peek is
/// one `recv(MSG_PEEK | MSG_DONTWAIT)` that leaves the socket's blocking mode
/// alone, so [`Peer::gone`] may run while the serving thread reads or writes
/// the stream. Elsewhere it flips the shared socket to non-blocking and back
/// and is only to be called while the serving thread waits on the handler. A
/// client that half-closes (sends, then shuts its writing end, still reading)
/// counts as gone.
#[derive(Clone, Debug)]
pub struct Peer(Arc<Held>);

#[derive(Debug)]
struct Held {
    cancelled: std::sync::atomic::AtomicBool,
    stream: TcpStream,
    /// Where a peek flips the socket to non-blocking and back, two at once
    /// would leave it blocking under the other's peek.
    peeking: Mutex<()>,
}

impl Peer {
    /// Interrupt pending socket reads and writes when an operation is cancelled.
    pub fn cancel(&self) {
        self.0
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = self.0.stream.shutdown(std::net::Shutdown::Both);
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.0.cancelled.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether the client closed its end. Bytes it sent ahead (a pipelined
    /// request) are not a close.
    #[must_use]
    pub fn gone(&self) -> bool {
        let _one = self
            .0
            .peeking
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        crate::parked::peer_gone(&self.0.stream)
    }
}

/// The peer of the request this thread is serving, when it is one.
#[must_use]
pub fn current() -> Option<Peer> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Clears the thread's peer when the connection's loop ends or the test that noted it does.
pub struct Scope;

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.with(|c| *c.borrow_mut() = None);
    }
}

/// Notes `stream` as the thread's peer for as long as the guard lives: one
/// duplicated descriptor a connection, none when it cannot be duplicated.
/// The connection loop calls it; so may a test standing in for one.
#[must_use]
pub fn enter(stream: &TcpStream) -> Scope {
    let held = stream.try_clone().ok().map(|stream| {
        Peer(Arc::new(Held {
            cancelled: Default::default(),
            stream,
            peeking: Mutex::new(()),
        }))
    });
    CURRENT.with(|c| *c.borrow_mut() = held);
    Scope
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use super::*;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let client = TcpStream::connect(listener.local_addr().expect("addr")).expect("connects");
        let (server, _) = listener.accept().expect("accepts");
        (server, client)
    }

    #[test]
    fn a_connection_is_gone_once_the_client_closes_not_while_it_sends() {
        let (server, mut client) = pair();
        let _scope = enter(&server);
        let peer = current().expect("noted");
        assert!(!peer.gone(), "open and quiet");
        client.write_all(b"x").expect("sends");
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!peer.gone(), "bytes ahead are not a close");
        let mut sink = [0u8; 1];
        std::io::Read::read_exact(&mut &server, &mut sink).expect("the byte is read");
        drop(client);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(peer.gone());
    }

    #[cfg(unix)]
    #[test]
    fn a_check_never_makes_a_concurrent_blocking_read_return_at_once() {
        use std::io::Read;
        let (server, _client) = pair();
        let _scope = enter(&server);
        let peer = current().expect("noted");
        server
            .set_read_timeout(Some(std::time::Duration::from_millis(5)))
            .expect("timeout");
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    assert!(!peer.gone());
                }
            });
            // Each read waits out its timeout: a socket flipped to
            // non-blocking by a check would answer at once.
            for _ in 0..200 {
                let started = std::time::Instant::now();
                let mut one = [0u8; 1];
                let _ = (&server).read(&mut one).expect_err("nothing was sent");
                assert!(started.elapsed() >= std::time::Duration::from_millis(3));
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }

    #[test]
    fn no_peer_is_noted_after_the_scope_ends() {
        let (server, _client) = pair();
        {
            let _scope = enter(&server);
            assert!(current().is_some());
        }
        assert!(current().is_none());
    }
}
