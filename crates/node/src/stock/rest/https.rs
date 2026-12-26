//! HTTPS to the Java nodes, as their security plugin serves it
//! (`plugins.security.ssl.http.*`): a ureq connector that wraps the plain
//! TCP connection of every `https` request in rustls with the member's own
//! client configuration, which presents no certificate (the plugin sees the
//! request's credentials, never a node's) and checks the node's against the
//! trusted CAs, and its name unless hostname verification is off. ureq's own
//! TLS cannot take a configuration built elsewhere.

use std::fmt;
use std::io::{Read, Write};
use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use ureq::unversioned::transport::time::{Duration, Instant};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

/// Wraps `https` connections in TLS with its configuration.
pub(crate) struct Tls(pub(crate) Arc<ClientConfig>);

impl fmt::Debug for Tls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tls").finish_non_exhaustive()
    }
}

impl<In: Transport> Connector<In> for Tls {
    type Out = Either<In, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        if details.uri.scheme_str() != Some("https") || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let host = details
            .uri
            .host()
            .ok_or(ureq::Error::Tls("an https address with no host"))?;
        // An IPv6 literal comes bracketed.
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        // ALLOC: the host name, once a connection.
        let name = ServerName::try_from(bare.to_owned())
            .map_err(|_| ureq::Error::Tls("an https host that is no name or address"))?;
        let mut conn = ClientConnection::new(Arc::clone(&self.0), name)?;
        let mut sock = TransportAdapter::new(transport.boxed(), Arc::clone(&details.current_time));
        // The TCP connect and the handshake share one connect budget.
        let mut budget = details.timeout;
        if let (Duration::Exact(left), Instant::Exact(now), Instant::Exact(start)) =
            (budget.after, (details.current_time)(), details.now)
        {
            budget.after =
                Duration::Exact(left.saturating_sub(now.saturating_duration_since(start)));
        }
        sock.set_timeout(budget);
        if let Err(e) = conn.complete_io(&mut sock) {
            if e.kind() == std::io::ErrorKind::TimedOut {
                return Err(e.into());
            }
            // Nothing was sent: a node whose certificate does not check
            // out, or that dropped the handshake, is passed over like one
            // that refused the connect, and named.
            oss_obs::warn!(
                "java node https handshake failed",
                host = bare,
                why = e.to_string().as_str()
            );
            return Err(ureq::Error::Rustls(
                match e
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                {
                    Some(tls) => tls.clone(),
                    // ALLOC: error path; one message.
                    None => rustls::Error::General(format!("the handshake ended: {e}")),
                },
            ));
        }
        // ALLOC: ureq's buffers for one connection, of its configured sizes.
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(TlsTransport {
            buffers,
            stream: StreamOwned { conn, sock },
        })))
    }
}

/// One TLS connection to a Java node.
pub(crate) struct TlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsTransport").finish_non_exhaustive()
    }
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = self
            .buffers
            .output()
            .get(..amount)
            .ok_or(ureq::Error::Tls("more output asked than buffered"))?;
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}
