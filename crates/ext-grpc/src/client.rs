//! The client of one plugin process: a worker thread that owns a small
//! runtime and the connection, started at the first call and not before.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use bytes::Bytes;
use h2::client::SendRequest;
use oss_ext::CallError;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::call::{failure_of, unary};
use crate::tls::Tls;
use crate::wire::{
    CALL_PATH, DESCRIBE_PATH, MAX_MANIFEST_BYTES, RESPONSE_OVERHEAD, encode_call, frame,
    parse_call_response, parse_describe_response,
};

/// Calls waiting for the worker; more are answered busy at once.
const QUEUE: usize = 64;
/// How long the caller waits beyond the deadline for the worker's answer.
const GRACE: Duration = Duration::from_millis(250);
/// The most bytes of response headers the client accepts.
const MAX_HEADER_BYTES: u32 = 16_384;

struct Job {
    path: &'static str,
    body: Vec<u8>,
    max_msg: usize,
    expires: Instant,
    reply: SyncSender<Result<Vec<u8>, CallError>>,
}

/// Where a plugin process listens.
#[derive(Clone, Debug)]
enum Endpoint {
    /// A Unix socket on this machine.
    Unix(PathBuf),
    /// An IP address and port, reached over mutual TLS. An address, never a
    /// host name: nothing is resolved, so nothing can be re-resolved.
    Tcp(SocketAddr, Tls),
}

/// A plugin process reached over a Unix socket, or over TCP with mutual TLS.
/// Making one opens nothing: the worker thread and the connection come with
/// the first call.
pub struct GrpcClient {
    endpoint: Endpoint,
    deadline: Duration,
    worker: Mutex<Option<Sender<Job>>>,
}

impl std::fmt::Debug for GrpcClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrpcClient")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl GrpcClient {
    /// A client of the plugin listening on the Unix socket `path`, whose
    /// calls end at `deadline`.
    pub fn new(path: impl Into<PathBuf>, deadline: Duration) -> Self {
        Self {
            endpoint: Endpoint::Unix(path.into()),
            deadline,
            worker: Mutex::new(None),
        }
    }

    /// A client of the plugin listening on `addr`, reached over mutual TLS
    /// with `tls`, whose calls end at `deadline`.
    pub fn tcp(addr: SocketAddr, tls: Tls, deadline: Duration) -> Self {
        Self {
            endpoint: Endpoint::Tcp(addr, tls),
            deadline,
            worker: Mutex::new(None),
        }
    }

    /// The manifest the plugin describes itself with.
    ///
    /// # Errors
    ///
    /// The failure, typed as a module's is.
    pub fn describe(&self) -> Result<Vec<u8>, CallError> {
        let answer = self.send(
            DESCRIBE_PATH,
            frame(&[]),
            MAX_MANIFEST_BYTES + RESPONSE_OVERHEAD,
        )?;
        parse_describe_response(&answer)
            .map(<[u8]>::to_vec)
            .map_err(|e| CallError::malformed_because(e.0))
    }

    /// Runs `point` on `input`, answering at most `max_out` bytes.
    ///
    /// # Errors
    ///
    /// The failure, typed as a module's is: a timeout is 504, an unreachable
    /// plugin 503, a broken answer 502, the plugin's refusal 400.
    pub fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        let body = frame(&encode_call(point, input, max_out));
        let answer = self.send(CALL_PATH, body, max_out.saturating_add(RESPONSE_OVERHEAD))?;
        let response =
            parse_call_response(&answer, max_out).map_err(|e| CallError::malformed_because(e.0))?;
        if response.status == 0 {
            Ok(response.output.to_vec())
        } else {
            Err(failure_of(response.status, response.detail))
        }
    }

    fn send(
        &self,
        path: &'static str,
        body: Vec<u8>,
        max_msg: usize,
    ) -> Result<Vec<u8>, CallError> {
        let (reply, answered) = sync_channel(1);
        let job = Job {
            path,
            body,
            max_msg,
            expires: Instant::now()
                .checked_add(self.deadline)
                .unwrap_or_else(Instant::now),
            reply,
        };
        {
            let mut worker = self
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tx = match worker.as_ref() {
                Some(tx) => tx.clone(),
                None => {
                    let tx = start(self.endpoint.clone(), self.deadline)?;
                    *worker = Some(tx.clone());
                    tx
                }
            };
            match tx.try_send(job) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => return Err(CallError::busy()),
                Err(TrySendError::Closed(_)) => {
                    *worker = None;
                    return Err(CallError::unavailable("the client's worker stopped"));
                }
            }
        }
        match answered.recv_timeout(self.deadline.saturating_add(GRACE)) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(CallError::timeout()),
            Err(RecvTimeoutError::Disconnected) => {
                Err(CallError::unavailable("the client's worker stopped"))
            }
        }
    }
}

fn start(endpoint: Endpoint, deadline: Duration) -> Result<Sender<Job>, CallError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|e| CallError::unavailable(&e.to_string()))?;
    let (tx, rx) = channel(QUEUE);
    std::thread::Builder::new()
        .name("oss-ext-grpc".to_owned())
        .spawn(move || runtime.block_on(work(rx, endpoint, deadline)))
        .map_err(|e| CallError::unavailable(&e.to_string()))?;
    Ok(tx)
}

fn unreachable(e: &impl ToString) -> CallError {
    CallError::unavailable(&e.to_string())
}

async fn connect(endpoint: &Endpoint, deadline: Duration) -> Result<SendRequest<Bytes>, CallError> {
    let attempt = async {
        match endpoint {
            Endpoint::Unix(path) => {
                handshake(
                    UnixStream::connect(path)
                        .await
                        .map_err(|e| unreachable(&e))?,
                )
                .await
            }
            Endpoint::Tcp(addr, tls) => {
                let tcp = TcpStream::connect(addr)
                    .await
                    .map_err(|e| unreachable(&e))?;
                let _ = tcp.set_nodelay(true);
                let stream = tls
                    .connector
                    .connect(tls.server_name.clone(), tcp)
                    .await
                    .map_err(|e| unreachable(&e))?;
                handshake(stream).await
            }
        }
    };
    tokio::time::timeout(deadline, attempt)
        .await
        .unwrap_or_else(|_| Err(CallError::timeout()))
}

async fn handshake<S>(stream: S) -> Result<SendRequest<Bytes>, CallError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    {
        let (send, connection) = h2::client::Builder::new()
            .max_header_list_size(MAX_HEADER_BYTES)
            .handshake::<_, Bytes>(stream)
            .await
            .map_err(|e| CallError::unavailable(&e.to_string()))?;
        // The connection is driven for as long as it lives; it makes no
        // request of its own and keeps no timer.
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(send)
    }
}

/// A connection ready for a request: the one held, or a new one when it is
/// gone. Only a call gets here, so nothing reconnects by itself.
async fn ready(
    held: &mut Option<SendRequest<Bytes>>,
    endpoint: &Endpoint,
    deadline: Duration,
) -> Result<SendRequest<Bytes>, CallError> {
    if let Some(send) = held.take()
        && let Ok(send) = send.ready().await
    {
        *held = Some(send.clone());
        return Ok(send);
    }
    let send = connect(endpoint, deadline).await?;
    let send = send
        .ready()
        .await
        .map_err(|e| CallError::unavailable(&e.to_string()))?;
    *held = Some(send.clone());
    Ok(send)
}

async fn work(mut rx: Receiver<Job>, endpoint: Endpoint, deadline: Duration) {
    let mut held = None;
    while let Some(job) = rx.recv().await {
        let now = Instant::now();
        if job.expires <= now {
            continue; // the caller has given up
        }
        let left = job.expires.saturating_duration_since(now);
        match ready(&mut held, &endpoint, left).await {
            Err(e) => {
                let _ = job.reply.send(Err(e));
            }
            Ok(send) => {
                tokio::spawn(async move {
                    let result =
                        unary(send, job.path, job.body, job.max_msg, left.min(deadline)).await;
                    let _ = job.reply.send(result);
                });
            }
        }
    }
}
