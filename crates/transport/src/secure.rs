//! The seam a channel's bytes pass through: plain TCP by default, or a
//! [`ChannelSecurity`] a node gives its server and client, which wraps each
//! socket (TLS, in a stock member joining a cluster that runs the security
//! plugin) and checks each request it carries.
//!
//! The plain path is the socket itself, as before the seam: a read or a
//! write is one match on an enum, never a copy.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Instant;

use crate::exception::RemoteException;

/// Wraps the sockets of a server or a client.
pub trait ChannelSecurity: Send + Sync {
    /// Wraps a socket the server accepted, its own handshake done by
    /// `deadline`.
    ///
    /// # Errors
    ///
    /// The peer failed the handshake, or did not finish it in time.
    fn accept(&self, stream: &TcpStream, deadline: Instant) -> io::Result<Secured>;

    /// Wraps a socket the client opened to `peer`, its own handshake done
    /// by `deadline`.
    ///
    /// # Errors
    ///
    /// As [`Self::accept`], and a peer whose identity is refused.
    fn connect(
        &self,
        stream: &TcpStream,
        peer: SocketAddr,
        deadline: Instant,
    ) -> io::Result<Secured>;

    /// Headers put on every request the client sends.
    fn request_headers(&self) -> &[(String, String)] {
        &[]
    }
}

/// A [`ChannelSecurity`] a server or client is given.
#[derive(Clone)]
pub struct Security(pub Arc<dyn ChannelSecurity>);

impl std::fmt::Debug for Security {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Security")
    }
}

/// A wrapped socket: its two halves and the check of each request read on
/// it. The halves share the socket's timeouts, which stay set on it.
pub struct Secured {
    /// The read half.
    pub read: Box<dyn SecureRead>,
    /// The write half.
    pub write: Box<dyn Write + Send>,
    /// Checks each request read on the channel before its message is held.
    pub authorize: Box<dyn Authorize>,
}

/// A wrapped read half.
pub trait SecureRead: Read + Send {
    /// Whether bytes are already held to read without waiting on the socket.
    fn buffered(&self) -> bool;
}

/// Checks one request against the channel it came on.
pub trait Authorize: Send + Sync {
    /// Refuses the request to answer with, or lets it through.
    ///
    /// # Errors
    ///
    /// The failure to answer the request with.
    fn check(&self, action: &str, headers: &[(String, String)]) -> Result<(), RemoteException>;
}

/// The read half of a channel.
pub enum ChannelReader {
    /// The socket.
    Plain(TcpStream),
    /// A wrapped socket.
    Secured(Box<dyn SecureRead>),
}

impl ChannelReader {
    /// Whether bytes are held to read without waiting on the socket.
    pub fn buffered(&self) -> bool {
        match self {
            Self::Plain(_) => false,
            Self::Secured(read) => read.buffered(),
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buf),
            Self::Secured(read) => read.read(buf),
        }
    }
}

/// The write half of a channel.
pub enum ChannelWriter {
    /// The socket.
    Plain(TcpStream),
    /// A wrapped socket, and the socket, to shut it down.
    Secured(Box<dyn Write + Send>, TcpStream),
}

impl ChannelWriter {
    /// Bounds how long a write blocks on the socket.
    ///
    /// # Errors
    ///
    /// As [`TcpStream::set_write_timeout`].
    pub fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Plain(stream) | Self::Secured(_, stream) => stream.set_write_timeout(timeout),
        }
    }

    /// Sets the socket's read timeout, which the read half shares.
    ///
    /// # Errors
    ///
    /// As [`TcpStream::set_read_timeout`].
    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Plain(stream) | Self::Secured(_, stream) => stream.set_read_timeout(timeout),
        }
    }

    /// Whether the peer closed the socket: the end of its stream is the next
    /// thing to read, with no byte before it. Asks without blocking and
    /// without taking anything from the read half; any other answer (a byte
    /// waiting, nothing yet, an error) is `false`.
    #[must_use]
    pub fn peer_closed(&self) -> bool {
        #[cfg(unix)]
        {
            use rustix::net::{RecvFlags, recv};
            let (Self::Plain(stream) | Self::Secured(_, stream)) = self;
            let mut byte = [0u8; 1];
            matches!(
                recv(stream, &mut byte, RecvFlags::PEEK | RecvFlags::DONTWAIT),
                Ok((_, 0))
            )
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Shuts the socket down both ways, as a broken channel is.
    ///
    /// # Errors
    ///
    /// As [`TcpStream::shutdown`].
    pub fn shutdown(&self) -> io::Result<()> {
        match self {
            Self::Plain(stream) | Self::Secured(_, stream) => {
                stream.shutdown(std::net::Shutdown::Both)
            }
        }
    }
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buf),
            Self::Secured(write, _) => write.write(buf),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.write_all(buf),
            Self::Secured(write, _) => write.write_all(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Secured(write, _) => write.flush(),
        }
    }
}

/// A channel's halves and its request check, plain or wrapped.
pub(crate) struct Halves {
    pub(crate) read: ChannelReader,
    pub(crate) write: ChannelWriter,
    pub(crate) authorize: Option<Box<dyn Authorize>>,
}

impl Halves {
    /// The socket's halves, unwrapped.
    ///
    /// # Errors
    ///
    /// The socket could not be cloned.
    pub(crate) fn plain(stream: TcpStream) -> io::Result<Self> {
        Ok(Self {
            read: ChannelReader::Plain(stream.try_clone()?),
            write: ChannelWriter::Plain(stream),
            authorize: None,
        })
    }

    /// The halves `secured` gives over `stream`.
    ///
    /// # Errors
    ///
    /// The socket could not be cloned.
    pub(crate) fn of(stream: TcpStream, secured: Secured) -> Self {
        Self {
            read: ChannelReader::Secured(secured.read),
            write: ChannelWriter::Secured(secured.write, stream),
            authorize: Some(secured.authorize),
        }
    }
}

#[cfg(test)]
#[path = "secure_tests.rs"]
mod tests;
