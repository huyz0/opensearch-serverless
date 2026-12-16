//! Request scratch buffers owned by one worker.
use super::*;
/// One worker's buffers and scratch, allocated once when it starts.
pub(crate) struct Worker {
    pub(crate) head_buf: PooledBuffer,
    pub(crate) read_buf: PooledBuffer,
    pub(crate) write_buf: PooledBuffer,
    pub(crate) head: Head,
    pub(crate) query: QueryParams,
    pub(crate) bound: Vec<PathParam>,
}

impl Worker {
    pub(crate) fn new(
        config: &ServerConfig,
        head_buf: PooledBuffer,
        read_buf: PooledBuffer,
        write_buf: PooledBuffer,
    ) -> Self {
        Self {
            head_buf,
            read_buf,
            write_buf,
            head: Head::new(config.max_headers),
            // ALLOC: once per worker; `max_query_params` pairs.
            query: QueryParams::with_capacity(config.max_query_params),
            // ALLOC: once per worker; a route binds at most MAX_SEGMENTS.
            bound: Vec::with_capacity(MAX_SEGMENTS),
        }
    }
}

/// Reads a complete head into `buf`, returning where it ends and how much
/// was read; `None` when the connection should close quietly, which it does
/// when a started head takes longer than `request_timeout` to complete.
pub(super) fn read_head(
    inbound: &mut Inbound<&Timed<'_>, &mut [u8]>,
    buf: &mut [u8],
    stream: &TcpStream,
    shared: &Shared,
    keep_alive: bool,
) -> Result<Option<(usize, usize)>, RestError> {
    let c = &shared.config;
    let limits = HeadLimits {
        max_initial_line: c.max_initial_line,
        max_header_bytes: c.max_header_bytes,
    };
    let mut filled = inbound.take_buffered(buf);
    let started = Instant::now();
    let mut first_byte = (filled > 0).then_some(started);
    let mut src = stream;
    loop {
        if let Scan::Complete(end) = head::scan(&buf[..filled], &limits)? {
            return Ok(Some((end, filled)));
        }
        if filled == buf.len() {
            return Err(RestError::illegal_argument("HTTP head larger than its buffer").closing());
        }
        let timeout = match first_byte {
            None => c.idle_poll,
            Some(t) => match c.request_timeout.checked_sub(t.elapsed()) {
                Some(left) if !left.is_zero() => left,
                _ => return Ok(None),
            },
        };
        let _ = stream.set_read_timeout(Some(timeout));
        match src.read(&mut buf[filled..]) {
            Ok(0) => return Ok(None),
            Ok(n) => {
                filled = filled.saturating_add(n);
                first_byte.get_or_insert_with(Instant::now);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if is_timeout(&e) && filled == 0 => {
                let idle = started.elapsed();
                let limit = if keep_alive {
                    c.idle_timeout
                } else {
                    c.request_timeout
                };
                let yield_to_waiting = keep_alive && shared.has_waiting();
                if shared.shutdown.load(Ordering::Acquire) || yield_to_waiting || idle >= limit {
                    return Ok(None);
                }
            }
            Err(_) => return Ok(None),
        }
    }
}
