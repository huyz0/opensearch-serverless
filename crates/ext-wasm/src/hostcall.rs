//! The `oss.host_call` import: a module asks the host for an operation
//! through a bridge to the thread that holds the host.

use std::sync::mpsc::{Receiver, SyncSender};

use wasmtime::{Caller, Extern};

use crate::module::{State, within, word};

/// Longest operation name a module may pass to `host_call`.
const MAX_OP_BYTES: u32 = 32;
/// Most bytes a module may send to, or take from, one `host_call`.
const MAX_HOST_BYTES: u32 = 4 * 1024 * 1024;
/// Fuel one `host_call` costs, and one more per this many bytes moved.
const HOST_FUEL: u64 = 10_000;
const HOST_FUEL_BYTES: u64 = 16;

/// One operation a module asked of the host.
pub(crate) struct Request {
    pub(crate) op: String,
    pub(crate) input: Vec<u8>,
    pub(crate) max_out: usize,
}

pub(crate) type Answer = Result<Vec<u8>, oss_ext::host::HostError>;

/// The way a call's module reaches the thread that holds the host: a
/// request goes out, the answer comes back, and the module waits between.
pub(crate) struct Bridge {
    pub(crate) ask: SyncSender<Request>,
    pub(crate) answers: Receiver<Answer>,
}

/// `oss.host_call(op, op_len, in, in_len, out, out_cap)`: runs the operation
/// through the host and writes its answer at `out`, returning the byte count,
/// or a negative [`HostError`](oss_ext::host::HostError) code.
pub(crate) fn host_call(c: &mut Caller<'_, State>, a: (i32, i32, i32, i32, i32, i32)) -> i32 {
    use oss_ext::host::HostError;
    let (op_ptr, op_len, in_ptr, in_len, out_ptr, out_cap) = (
        word(a.0),
        word(a.1),
        word(a.2),
        word(a.3),
        word(a.4),
        word(a.5),
    );
    let Some(Extern::Memory(m)) = c.get_export("memory") else {
        return HostError::Failed.code();
    };
    let mem = m.data_size(&*c);
    if op_len > MAX_OP_BYTES
        || in_len > MAX_HOST_BYTES
        || !within(out_ptr, out_cap.min(MAX_HOST_BYTES), mem)
    {
        return HostError::Invalid.code();
    }
    let cost = HOST_FUEL.saturating_add(u64::from(in_len) / HOST_FUEL_BYTES);
    let left = c.get_fuel().unwrap_or(0);
    let _ = c.set_fuel(left.saturating_sub(cost));
    // A pointer or length outside memory copies nothing: the range is
    // looked up before any buffer is made.
    let copy = |ptr: u32, len: u32| -> Option<Vec<u8>> {
        let start = ptr as usize;
        // ALLOC: at most MAX_OP_BYTES or MAX_HOST_BYTES, and inside the module's memory.
        m.data(&*c)
            .get(start..start.checked_add(len as usize)?)
            .map(<[u8]>::to_vec)
    };
    let (Some(op), Some(input)) = (copy(op_ptr, op_len), copy(in_ptr, in_len)) else {
        return HostError::Invalid.code();
    };
    let Ok(op) = String::from_utf8(op) else {
        return HostError::Invalid.code();
    };
    let max_out = out_cap.min(MAX_HOST_BYTES) as usize;
    let Some(bridge) = c.data().bridge.as_ref() else {
        return HostError::Denied.code();
    };
    let request = Request { op, input, max_out };
    if bridge.ask.send(request).is_err() {
        return HostError::Unavailable.code();
    }
    let answer = match bridge.answers.recv() {
        Ok(a) => a,
        Err(_) => return HostError::Unavailable.code(),
    };
    match answer {
        Err(e) => e.code(),
        Ok(bytes) if bytes.len() > max_out => HostError::TooLarge.code(),
        Ok(bytes) => {
            let moved = (bytes.len() as u64) / HOST_FUEL_BYTES;
            let left = c.get_fuel().unwrap_or(0);
            let _ = c.set_fuel(left.saturating_sub(moved));
            match m.write(&mut *c, out_ptr as usize, &bytes) {
                Ok(()) => i32::try_from(bytes.len()).unwrap_or(i32::MAX),
                Err(_) => HostError::Invalid.code(),
            }
        }
    }
}
