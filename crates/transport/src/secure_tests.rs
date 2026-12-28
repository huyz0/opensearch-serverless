//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;

/// A connected loopback pair: ours, theirs.
fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (theirs, _) = listener.accept().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    (ours, theirs)
}

/// A wrapped write half that sends nothing until flushed.
struct Held {
    socket: TcpStream,
    held: Arc<Mutex<Vec<u8>>>,
}

impl Write for Held {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.held.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let held = std::mem::take(&mut *self.held.lock().unwrap());
        self.socket.write_all(&held)
    }
}

struct Holding(bool);

impl Read for Holding {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl SecureRead for Holding {
    fn buffered(&self) -> bool {
        self.0
    }
}

/// A writer, the far end of its socket, and what its half holds unflushed.
type Writer = (ChannelWriter, TcpStream, Arc<Mutex<Vec<u8>>>);

fn writers() -> Vec<Writer> {
    let (plain, plain_theirs) = pair();
    let (wrapped, wrapped_theirs) = pair();
    let held = Arc::new(Mutex::new(Vec::new()));
    let write = Held {
        socket: wrapped.try_clone().unwrap(),
        held: Arc::clone(&held),
    };
    vec![
        (
            ChannelWriter::Plain(plain),
            plain_theirs,
            Arc::new(Mutex::new(Vec::new())),
        ),
        (
            ChannelWriter::Secured(Box::new(write), wrapped),
            wrapped_theirs,
            held,
        ),
    ]
}

#[test]
fn a_write_goes_through_the_half_and_a_flush_sends_what_it_holds() {
    for (mut writer, mut theirs, held) in writers() {
        assert_eq!(writer.write(b"abc").unwrap(), 3);
        writer.write_all(b"de").unwrap();
        writer.flush().unwrap();
        assert!(
            held.lock().unwrap().is_empty(),
            "the flush reached the half"
        );
        let mut got = [0u8; 5];
        theirs.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"abcde");
    }
}

#[test]
fn the_timeouts_are_set_on_the_socket_the_halves_share() {
    for (writer, _, _) in writers() {
        let socket = match &writer {
            ChannelWriter::Plain(s) | ChannelWriter::Secured(_, s) => s.try_clone().unwrap(),
        };
        writer
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        writer
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(
            socket.write_timeout().unwrap(),
            Some(Duration::from_secs(3))
        );
        assert_eq!(socket.read_timeout().unwrap(), Some(Duration::from_secs(5)));
    }
}

#[test]
fn a_reader_says_what_its_half_holds_and_a_socket_holds_nothing() {
    let (plain, _theirs) = pair();
    assert!(!ChannelReader::Plain(plain).buffered());
    assert!(ChannelReader::Secured(Box::new(Holding(true))).buffered());
    assert!(!ChannelReader::Secured(Box::new(Holding(false))).buffered());
}

struct Bare;

impl ChannelSecurity for Bare {
    fn accept(&self, _: &TcpStream, _: Instant) -> io::Result<Secured> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn connect(&self, _: &TcpStream, _: SocketAddr, _: Instant) -> io::Result<Secured> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[test]
fn a_security_names_no_headers_unless_it_says_so_and_prints_no_secrets() {
    let security = Security(Arc::new(Bare));
    assert!(security.0.request_headers().is_empty());
    assert_eq!(format!("{security:?}"), "Security");
}

/// Asks `writer` until it says the peer closed, for up to two seconds: the
/// end reaches the socket a moment after the far end closes.
fn closed_soon(writer: &ChannelWriter) -> bool {
    let until = std::time::Instant::now()
        .checked_add(Duration::from_secs(2))
        .unwrap();
    while std::time::Instant::now() < until {
        if writer.peer_closed() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[cfg(unix)]
#[test]
fn a_closed_peer_is_seen_without_taking_a_byte_from_the_read_half() {
    for (writer, mut theirs, _) in writers() {
        assert!(!writer.peer_closed(), "open, nothing sent");
        theirs.write_all(b"z").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!writer.peer_closed(), "a byte waits before any end");
        drop(theirs);
        std::thread::sleep(Duration::from_millis(50));
        assert!(!writer.peer_closed(), "the byte still comes first");
        let (ChannelWriter::Plain(stream) | ChannelWriter::Secured(_, stream)) = &writer;
        let mut byte = [0u8; 1];
        (&*stream).read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"z", "the peek took nothing");
        assert!(closed_soon(&writer), "the end is next");
        assert!(writer.peer_closed(), "and stays");
    }
}
