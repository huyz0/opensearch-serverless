//! A TCP proxy in front of a node that can freeze, as a host does that
//! stops answering with its connections open: once frozen it forwards no
//! byte either way, closes nothing it holds, and takes new connections
//! without answering them.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

pub(super) struct Frozen {
    /// Where callers connect.
    pub(super) address: SocketAddr,
    frozen: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    // Every socket either side opened, held open until the proxy drops.
    held: Arc<Mutex<Vec<TcpStream>>>,
}

impl Frozen {
    /// Forwards connections made to [`Self::address`] to `to`.
    pub(super) fn start(to: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("an address");
        let frozen = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let held = Arc::new(Mutex::new(Vec::new()));
        let (f, s, h) = (Arc::clone(&frozen), Arc::clone(&stop), Arc::clone(&held));
        thread::spawn(move || {
            for caller in listener.incoming() {
                if s.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(caller) = caller else { continue };
                if let Ok(c) = caller.try_clone() {
                    h.lock().unwrap().push(c);
                }
                if f.load(Ordering::Relaxed) {
                    continue;
                }
                let Ok(node) = TcpStream::connect(to) else {
                    continue;
                };
                if let Ok(n) = node.try_clone() {
                    h.lock().unwrap().push(n);
                }
                let (Ok(c2), Ok(n2)) = (caller.try_clone(), node.try_clone()) else {
                    continue;
                };
                copy(caller, n2, Arc::clone(&f));
                copy(node, c2, Arc::clone(&f));
            }
        });
        Self {
            address,
            frozen,
            stop,
            held,
        }
    }

    /// From now on nothing passes and nothing is closed.
    pub(super) fn freeze(&self) {
        self.frozen.store(true, Ordering::Relaxed);
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address);
        for s in self.held.lock().unwrap().drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

// Copies `from` to `to` until frozen or closed; frozen, it reads and drops
// what comes and never closes `to`.
fn copy(mut from: TcpStream, mut to: TcpStream, frozen: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut buf = vec![0_u8; 64 << 10];
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => {
                    if !frozen.load(Ordering::Relaxed) {
                        let _ = to.shutdown(Shutdown::Write);
                    }
                    return;
                }
                Ok(n) => {
                    if frozen.load(Ordering::Relaxed) {
                        continue;
                    }
                    if to.write_all(&buf[..n]).is_err() {
                        return;
                    }
                }
            }
        }
    });
}
