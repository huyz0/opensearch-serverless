//! Accepting connections: the bounds, the handshakes, and the HTTP/2 connection loop.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http::HeaderValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use crate::config::STREAMS_PER_CONNECTION;
use crate::grpc;
use crate::preface::{self, Client, Transport};
use crate::stream::{self, Shared};

/// The TCP listeners' acceptor, replaced whole by a reload; a handshake takes the one current
/// when it starts.
pub(crate) type Tls = Arc<std::sync::RwLock<TlsAcceptor>>;

/// What a listener speaks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// HTTP/2 bridged stream by stream.
    Http,
    /// gRPC calls.
    Grpc,
}

/// Accepts on `listener` until `stop` fires; a connection past `max_connections` is closed unread.
pub(crate) async fn accept_loop(
    listener: TcpListener,
    tls: Option<Tls>,
    kind: Kind,
    alt_svc: Option<HeaderValue>,
    shared: Arc<Shared>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            accepted = listener.accept() => {
                let Ok((socket, peer)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                let Ok(permit) = Arc::clone(&shared.connections).try_acquire_owned() else {
                    drop(socket);
                    continue;
                };
                let tls = tls.clone();
                let shared = Arc::clone(&shared);
                let alt_svc = alt_svc.clone();
                let mut stop = stop.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    tokio::select! {
                        _ = stop.changed() => {}
                        () = connection(socket, peer, tls, kind, alt_svc, shared) => {}
                    }
                });
            }
        }
    }
}

async fn connection(
    socket: TcpStream,
    peer: std::net::SocketAddr,
    tls: Option<Tls>,
    kind: Kind,
    alt_svc: Option<HeaderValue>,
    shared: Arc<Shared>,
) {
    let _ = socket.set_nodelay(true);
    let handshake = shared.config.handshake_timeout;
    let current = tls.map(|t| {
        t.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    });
    let Some(acceptor) = current else {
        h2_connection(socket, kind, alt_svc, shared, Arc::new(Client::at(peer))).await;
        return;
    };
    let Ok(Ok(secured)) = timeout(handshake, acceptor.accept(socket)).await else {
        return;
    };
    // The name the verified client certificate carries, read once for the connection.
    let dn = shared.config.subject_attribute == crate::subject::DN;
    let subject: Option<Arc<str>> = secured
        .get_ref()
        .1
        .peer_certificates()
        .and_then(<[_]>::first)
        .and_then(|leaf| {
            if dn {
                crate::subject_dn::dn_of(leaf.as_ref())
            } else {
                crate::subject::name_of(leaf.as_ref(), &shared.config.subject_attribute)
            }
        })
        .map(Arc::from);
    let client = Client { peer, subject, dn };
    let gate = shared.config.output_gate.clone();
    let serve = async move {
        if secured.get_ref().1.alpn_protocol() == Some(b"h2".as_slice()) {
            h2_connection(secured, kind, alt_svc, shared, Arc::new(client)).await;
        } else if kind == Kind::Http {
            passthrough(secured, shared, &client).await;
        }
    };
    let Some(gate) = gate else { return serve.await };
    // ALLOC: one wake-up handle per gated TLS connection.
    let notify = Arc::new(tokio::sync::Notify::new());
    let wake: crate::OutputWaker = {
        let notify = notify.clone();
        Arc::new(move || notify.notify_one())
    };
    let Ok(Some(permit)) = tokio::task::spawn_blocking(move || gate.register(peer, wake)).await
    else {
        return;
    };
    // Wait to be woken rather than polling the permit, so a connection costs
    // no wake-ups while its registration stands. Drop the TLS driver and all
    // unsent output before the permit can release.
    tokio::select! {
        biased;
        () = revoked(&*permit, &notify) => {},
        () = serve => {},
    }
    tokio::task::spawn_blocking(move || drop(permit));
}

/// Completes once `permit` is no longer active: woken by `notify`, or by
/// its own deadline.
async fn revoked(permit: &dyn crate::OutputPermit, notify: &tokio::sync::Notify) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !permit.active() {
            return;
        }
        match permit.deadline_millis() {
            None => notified.await,
            Some(end) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                tokio::select! {
                    () = notified => {},
                    () = tokio::time::sleep(Duration::from_millis(end.saturating_sub(now))) => {},
                }
            }
        }
    }
}

/// A TLS client that did not offer `h2`: after the preface, its HTTP/1.1 bytes go to the server
/// as they are. It holds a stream while it is open, unless the server serves no one but this
/// edge: then the server's own connection bound refuses one past it, with its 503.
async fn passthrough<IO: AsyncRead + AsyncWrite + Unpin>(
    mut io: IO,
    shared: Arc<Shared>,
    client: &Client,
) {
    let _stream = if shared.config.sole_client {
        None
    } else {
        let Ok(stream) = Arc::clone(&shared.streams).try_acquire_owned() else {
            return;
        };
        Some(stream)
    };
    let Ok(mut upstream) = preface::connect(&shared, Some(client), Transport::Passthrough).await
    else {
        return;
    };
    let _ = tokio::io::copy_bidirectional(&mut io, &mut upstream).await;
}

struct Active(Arc<AtomicUsize>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn h2_connection<IO: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    io: IO,
    kind: Kind,
    alt_svc: Option<HeaderValue>,
    shared: Arc<Shared>,
    client: Arc<Client>,
) {
    let window = u32::try_from(shared.config.stream_buffer).unwrap_or(u32::MAX);
    let streams = u32::try_from(STREAMS_PER_CONNECTION).unwrap_or(16);
    let header_list = u32::try_from(shared.config.max_header_bytes).unwrap_or(u32::MAX);
    let mut builder = h2::server::Builder::new();
    builder
        .initial_window_size(window)
        .initial_connection_window_size(window.saturating_mul(streams))
        .max_concurrent_streams(streams)
        .max_header_list_size(header_list)
        .max_send_buffer_size(shared.config.stream_buffer)
        .max_pending_accept_reset_streams(8);
    let Ok(Ok(mut conn)) = timeout(shared.config.handshake_timeout, builder.handshake(io)).await
    else {
        return;
    };
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        let accepted = match timeout(shared.config.idle_timeout, conn.accept()).await {
            Ok(next) => next,
            Err(_) if active.load(Ordering::Acquire) == 0 => return,
            Err(_) => continue,
        };
        let Some(Ok((request, respond))) = accepted else {
            return;
        };
        active.fetch_add(1, Ordering::AcqRel);
        let guard = Active(Arc::clone(&active));
        let shared = Arc::clone(&shared);
        let alt_svc = alt_svc.clone();
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let _guard = guard;
            match kind {
                Kind::Http => stream::serve(request, respond, alt_svc, shared, client).await,
                Kind::Grpc => grpc::serve(request, respond, shared, client).await,
            }
        });
    }
}
