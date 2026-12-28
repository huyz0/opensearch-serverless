//! The frames the node and `oss-torch-worker` exchange over the worker's stdin and
//! stdout (ADR 0096): a length, then a tag and its fields, all big-endian. This file uses
//! only `std`, so the worker includes it by path and the two sides cannot drift.
//!
//! Every count and length is checked against the bytes left in the frame, and against the
//! bounds below, before anything is allocated for it.

use std::io::{self, Read, Write};

/// The protocol's version, the first thing each side says.
pub const VERSION: u32 = 1;
/// The most bytes of one frame.
pub const MAX_FRAME: usize = 64 << 20;
/// The most tensors in one frame.
pub const MAX_TENSORS: usize = 16;
/// The most dimensions of a tensor.
pub const MAX_DIMS: usize = 8;
/// The most elements of one input tensor.
pub const MAX_INPUT_ELEMENTS: usize = 1 << 20;
/// The most elements of one output tensor.
pub const MAX_OUTPUT_ELEMENTS: usize = 16 << 20;
/// The longest name or message, in bytes.
pub const MAX_TEXT: usize = 4096;

const HELLO: u8 = 1;
const LOAD: u8 = 2;
const FORWARD: u8 = 3;
const HELLO_OK: u8 = 0x81;
const OK: u8 = 0x82;
const ERR: u8 = 0x83;
const OUTPUTS: u8 = 0x84;

/// Why a frame could not be read or written.
#[derive(Debug)]
pub enum ProtoError {
    /// The stream failed or ended.
    Io(io::Error),
    /// The frame breaks the format or a bound.
    Bad(&'static str),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Io(e) => write!(f, "worker stream: {e}"),
            ProtoError::Bad(why) => write!(f, "worker frame: {why}"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<io::Error> for ProtoError {
    fn from(e: io::Error) -> Self {
        ProtoError::Io(e)
    }
}

/// An output tensor's values.
#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    /// `INT64`.
    I64(Vec<i64>),
    /// `FLOAT32`.
    F32(Vec<f32>),
}

/// One output of a forward call, flattened as `lucene-ml` documents.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    /// The dict key it came under; empty outside a dict.
    pub name: String,
    /// The dict it came from, from 1; 0 outside a dict.
    pub group: u32,
    /// The dimensions.
    pub shape: Vec<u32>,
    /// The values.
    pub data: Data,
}

/// What the node asks of a worker.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// The node's version.
    Hello(u32),
    /// Load the TorchScript file at this path.
    Load(String),
    /// Run `forward`: each input is a name and the values of a `[1, len]` int64 tensor.
    Forward(Vec<(String, Vec<i64>)>),
}

/// What a worker answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    /// The worker's version.
    Hello(u32),
    /// The request was done.
    Ok,
    /// The request failed, with this text.
    Err(String),
    /// A forward call's outputs.
    Outputs(Vec<Out>),
}

/// Appends frames' fields.
struct Put(Vec<u8>);

impl Put {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn text(&mut self, s: &str) -> Result<(), ProtoError> {
        if s.len() > MAX_TEXT {
            return Err(ProtoError::Bad("a text is too long"));
        }
        self.u32(u32::try_from(s.len()).map_err(|_| ProtoError::Bad("a text is too long"))?);
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Reads a frame's fields, never past its end.
struct Take<'a>(&'a [u8]);

impl<'a> Take<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        if n > self.0.len() {
            return Err(ProtoError::Bad("a frame ends early"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, ProtoError> {
        self.bytes(1)?
            .first()
            .copied()
            .ok_or(ProtoError::Bad("a frame ends early"))
    }
    fn u32(&mut self) -> Result<u32, ProtoError> {
        let b: [u8; 4] = self
            .bytes(4)?
            .try_into()
            .map_err(|_| ProtoError::Bad("a frame ends early"))?;
        Ok(u32::from_be_bytes(b))
    }
    fn count(&mut self, max: usize) -> Result<usize, ProtoError> {
        let n = usize::try_from(self.u32()?).map_err(|_| ProtoError::Bad("a count is too big"))?;
        if n > max {
            return Err(ProtoError::Bad("a count is past its bound"));
        }
        Ok(n)
    }
    fn text(&mut self) -> Result<String, ProtoError> {
        let n = self.count(MAX_TEXT)?;
        String::from_utf8(self.bytes(n)?.to_vec())
            .map_err(|_| ProtoError::Bad("a text is not UTF-8"))
    }
    fn done(&self) -> Result<(), ProtoError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ProtoError::Bad("a frame has trailing bytes"))
        }
    }
}

fn send(w: &mut impl Write, frame: &Put) -> Result<(), ProtoError> {
    if frame.0.len() > MAX_FRAME {
        return Err(ProtoError::Bad("a frame is too big"));
    }
    let len = u32::try_from(frame.0.len()).map_err(|_| ProtoError::Bad("a frame is too big"))?;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(&frame.0)?;
    w.flush()?;
    Ok(())
}

/// Reads one frame's payload; a length past the bound is refused before it is allocated.
fn receive(r: &mut impl Read) -> Result<Vec<u8>, ProtoError> {
    let mut head = [0u8; 4];
    r.read_exact(&mut head)?;
    let len = usize::try_from(u32::from_be_bytes(head))
        .map_err(|_| ProtoError::Bad("a frame is too big"))?;
    if len == 0 || len > MAX_FRAME {
        return Err(ProtoError::Bad("a frame is empty or past the bound"));
    }
    // ALLOC: one frame, at most MAX_FRAME, checked above.
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(payload)
}

/// Writes a request.
///
/// # Errors
/// The stream fails, or the request is past a bound.
pub fn write_request(w: &mut impl Write, request: &Request) -> Result<(), ProtoError> {
    let mut p = Put(Vec::new());
    match request {
        Request::Hello(v) => {
            p.u8(HELLO);
            p.u32(*v);
        }
        Request::Load(path) => {
            p.u8(LOAD);
            p.text(path)?;
        }
        Request::Forward(inputs) => {
            if inputs.len() > MAX_TENSORS {
                return Err(ProtoError::Bad("too many input tensors"));
            }
            p.u8(FORWARD);
            p.u32(u32::try_from(inputs.len()).map_err(|_| ProtoError::Bad("too many inputs"))?);
            for (name, values) in inputs {
                if values.is_empty() || values.len() > MAX_INPUT_ELEMENTS {
                    return Err(ProtoError::Bad("an input tensor is empty or too long"));
                }
                p.text(name)?;
                p.u32(u32::try_from(values.len()).map_err(|_| ProtoError::Bad("too long"))?);
                for v in values {
                    p.0.extend_from_slice(&v.to_be_bytes());
                }
            }
        }
    }
    send(w, &p)
}

/// Reads a request.
///
/// # Errors
/// The stream fails, or the frame breaks the format or a bound.
pub fn read_request(r: &mut impl Read) -> Result<Request, ProtoError> {
    let payload = receive(r)?;
    let mut t = Take(&payload);
    let request = match t.u8()? {
        HELLO => Request::Hello(t.u32()?),
        LOAD => Request::Load(t.text()?),
        FORWARD => {
            let n = t.count(MAX_TENSORS)?;
            let mut inputs = Vec::new();
            for _ in 0..n {
                let name = t.text()?;
                let len = t.count(MAX_INPUT_ELEMENTS)?;
                if len == 0 {
                    return Err(ProtoError::Bad("an input tensor is empty"));
                }
                let raw = t.bytes(len.checked_mul(8).ok_or(ProtoError::Bad("too long"))?)?;
                // ALLOC: len values, at most MAX_INPUT_ELEMENTS, backed by the frame's bytes.
                let values = raw
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| i64::from_be_bytes(*c))
                    .collect();
                inputs.push((name, values));
            }
            Request::Forward(inputs)
        }
        _ => return Err(ProtoError::Bad("an unknown request")),
    };
    t.done()?;
    Ok(request)
}

/// Writes a response.
///
/// # Errors
/// The stream fails, or the response is past a bound.
pub fn write_response(w: &mut impl Write, response: &Response) -> Result<(), ProtoError> {
    let mut p = Put(Vec::new());
    match response {
        Response::Hello(v) => {
            p.u8(HELLO_OK);
            p.u32(*v);
        }
        Response::Ok => p.u8(OK),
        Response::Err(text) => {
            p.u8(ERR);
            // The cut keeps a long message whole enough to read and inside the bound.
            let mut end = text.len().min(MAX_TEXT);
            while !text.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            p.text(text.get(..end).unwrap_or_default())?;
        }
        Response::Outputs(outs) => {
            if outs.len() > MAX_TENSORS {
                return Err(ProtoError::Bad("too many output tensors"));
            }
            p.u8(OUTPUTS);
            p.u32(u32::try_from(outs.len()).map_err(|_| ProtoError::Bad("too many outputs"))?);
            for o in outs {
                if o.shape.len() > MAX_DIMS {
                    return Err(ProtoError::Bad("too many dimensions"));
                }
                p.text(&o.name)?;
                p.u32(o.group);
                p.u32(u32::try_from(o.shape.len()).map_err(|_| ProtoError::Bad("dims"))?);
                for d in &o.shape {
                    p.u32(*d);
                }
                match &o.data {
                    Data::I64(v) => {
                        check_output_len(v.len())?;
                        p.u8(0);
                        p.u32(u32::try_from(v.len()).map_err(|_| ProtoError::Bad("long"))?);
                        for x in v {
                            p.0.extend_from_slice(&x.to_be_bytes());
                        }
                    }
                    Data::F32(v) => {
                        check_output_len(v.len())?;
                        p.u8(1);
                        p.u32(u32::try_from(v.len()).map_err(|_| ProtoError::Bad("long"))?);
                        for x in v {
                            p.0.extend_from_slice(&x.to_be_bytes());
                        }
                    }
                }
            }
        }
    }
    send(w, &p)
}

fn check_output_len(n: usize) -> Result<(), ProtoError> {
    if n > MAX_OUTPUT_ELEMENTS {
        Err(ProtoError::Bad("an output tensor is too long"))
    } else {
        Ok(())
    }
}

/// Reads a response.
///
/// # Errors
/// The stream fails, or the frame breaks the format or a bound.
pub fn read_response(r: &mut impl Read) -> Result<Response, ProtoError> {
    let payload = receive(r)?;
    let mut t = Take(&payload);
    let response = match t.u8()? {
        HELLO_OK => Response::Hello(t.u32()?),
        OK => Response::Ok,
        ERR => Response::Err(t.text()?),
        OUTPUTS => {
            let n = t.count(MAX_TENSORS)?;
            let mut outs = Vec::new();
            for _ in 0..n {
                let name = t.text()?;
                let group = t.u32()?;
                let dims = t.count(MAX_DIMS)?;
                let mut shape = Vec::new();
                for _ in 0..dims {
                    shape.push(t.u32()?);
                }
                let kind = t.u8()?;
                let len = t.count(MAX_OUTPUT_ELEMENTS)?;
                let width = if kind == 0 { 8 } else { 4 };
                let raw = t.bytes(len.checked_mul(width).ok_or(ProtoError::Bad("long"))?)?;
                let data = match kind {
                    // ALLOC: len values, at most MAX_OUTPUT_ELEMENTS, backed by the frame's bytes.
                    0 => Data::I64(
                        raw.as_chunks::<8>()
                            .0
                            .iter()
                            .map(|c| i64::from_be_bytes(*c))
                            .collect(),
                    ),
                    1 => Data::F32(
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|c| f32::from_be_bytes(*c))
                            .collect(),
                    ),
                    _ => return Err(ProtoError::Bad("an unknown tensor type")),
                };
                outs.push(Out {
                    name,
                    group,
                    shape,
                    data,
                });
            }
            Response::Outputs(outs)
        }
        _ => return Err(ProtoError::Bad("an unknown response")),
    };
    t.done()?;
    Ok(response)
}

#[cfg(test)]
#[path = "torch_proto/tests.rs"]
mod tests;
