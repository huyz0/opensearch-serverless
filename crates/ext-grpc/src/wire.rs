//! The messages of the plugin service and the gRPC frame around them.
//!
//! ```proto
//! service Plugin {
//!   rpc Describe(DescribeRequest) returns (DescribeResponse);
//!   rpc Call(CallRequest) returns (CallResponse);
//! }
//! message DescribeRequest {}
//! message DescribeResponse { bytes manifest = 1; }
//! message CallRequest  { string point = 1; bytes input = 2; uint32 max_out = 3; }
//! message CallResponse { uint32 status = 1; bytes output = 2; bytes detail = 3; }
//! ```
//!
//! `status` is the ABI's status code without its sign: 0 is success, 1 the
//! output did not fit, 2 malformed input, and so on to 7. A message is read
//! under a bound given by the caller, every length is checked against what is
//! left before it is used, a field that appears twice or with the wrong wire
//! type is refused, and an unknown field is skipped.

/// A message that does not follow the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireError(pub &'static str);

/// The service path of `Describe`.
pub const DESCRIBE_PATH: &str = "/serverless.plugin.v1.Plugin/Describe";
/// The service path of `Call`.
pub const CALL_PATH: &str = "/serverless.plugin.v1.Plugin/Call";
/// The most bytes of a `Describe` answer's manifest.
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
/// What a response message may add to its output: the status and the lengths
/// and a detail of at most 256 bytes.
pub const RESPONSE_OVERHEAD: usize = 512;

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(((v & 0x7f) as u8).wrapping_add(0x80));
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_bytes(out: &mut Vec<u8>, field: u8, bytes: &[u8]) {
    out.push(field.wrapping_shl(3).wrapping_add(2));
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// The gRPC frame (flag 0, a four-byte big-endian length) around `message`.
pub fn frame(message: &[u8]) -> Vec<u8> {
    // ALLOC: one request frame, the message plus its five bytes.
    let mut out = Vec::with_capacity(message.len().saturating_add(5));
    out.push(0);
    out.extend_from_slice(
        &u32::try_from(message.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    out.extend_from_slice(message);
    out
}

/// The message inside one complete gRPC frame, when the frame is uncompressed
/// and its length is exactly what follows its header and at most `max`.
///
/// # Errors
///
/// [`WireError`] for a short, compressed, oversized or trailing-byte frame.
pub fn unframe(bytes: &[u8], max: usize) -> Result<&[u8], WireError> {
    let (head, body) = bytes.split_at_checked(5).ok_or(WireError("short frame"))?;
    if head[0] != 0 {
        return Err(WireError("compressed message"));
    }
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > max {
        return Err(WireError("message over its bound"));
    }
    if len != body.len() {
        return Err(WireError("frame length differs from its body"));
    }
    Ok(body)
}

/// The `CallRequest` message for `point`, `input` and `max_out`.
pub fn encode_call(point: &str, input: &[u8], max_out: usize) -> Vec<u8> {
    // ALLOC: one request message, the input plus a few bytes.
    let mut out = Vec::with_capacity(input.len().saturating_add(point.len()).saturating_add(24));
    put_bytes(&mut out, 1, point.as_bytes());
    put_bytes(&mut out, 2, input);
    out.push(3 << 3);
    put_varint(&mut out, u64::try_from(max_out).unwrap_or(u64::MAX));
    out
}

/// The `CallResponse` message a plugin answers (the server's side, used by
/// the test server and the SDK's server shim).
pub fn encode_call_response(status: u32, output: &[u8], detail: &[u8]) -> Vec<u8> {
    // ALLOC: one response message, the output plus a few bytes.
    let mut out = Vec::with_capacity(output.len().saturating_add(detail.len()).saturating_add(24));
    out.push(1 << 3);
    put_varint(&mut out, u64::from(status));
    put_bytes(&mut out, 2, output);
    put_bytes(&mut out, 3, detail);
    out
}

/// The `DescribeResponse` message for `manifest`.
pub fn encode_describe_response(manifest: &[u8]) -> Vec<u8> {
    // ALLOC: one response message, the manifest plus a few bytes.
    let mut out = Vec::with_capacity(manifest.len().saturating_add(8));
    put_bytes(&mut out, 1, manifest);
    out
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Result<u64, WireError> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let (&b, rest) = self.0.split_first().ok_or(WireError("short varint"))?;
            self.0 = rest;
            if shift == 63 && b > 1 {
                return Err(WireError("varint over 64 bits"));
            }
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(WireError("varint over 10 bytes"))
    }

    fn bytes(&mut self) -> Result<&'a [u8], WireError> {
        let len = usize::try_from(self.varint()?).map_err(|_| WireError("length"))?;
        let (head, rest) = self
            .0
            .split_at_checked(len)
            .ok_or(WireError("length past the message"))?;
        self.0 = rest;
        Ok(head)
    }

    /// The next field's number and, for a varint field, its value; a
    /// length-delimited field is left for [`Reader::bytes`].
    fn tag(&mut self) -> Result<Option<(u64, u8)>, WireError> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let t = self.varint()?;
        Ok(Some((t >> 3, (t & 7) as u8)))
    }

    fn skip(&mut self, wire: u8) -> Result<(), WireError> {
        match wire {
            0 => self.varint().map(drop),
            2 => self.bytes().map(drop),
            _ => Err(WireError("unsupported wire type")),
        }
    }
}

/// A `CallRequest` as a plugin's server reads it.
#[derive(Debug, PartialEq, Eq)]
pub struct CallRequest<'a> {
    /// The point's name.
    pub point: &'a str,
    /// The point's input.
    pub input: &'a [u8],
    /// The most output bytes the host accepts.
    pub max_out: usize,
}

/// Reads a `CallRequest` whose input may be at most `max_in` bytes.
///
/// # Errors
///
/// [`WireError`] for a malformed message, a repeated or mistyped known
/// field, a point that is not UTF-8, or an input over `max_in`.
pub fn parse_call_request(message: &[u8], max_in: usize) -> Result<CallRequest<'_>, WireError> {
    let mut r = Reader(message);
    let (mut point, mut input, mut max_out) = (None, None, None);
    while let Some((field, wire)) = r.tag()? {
        match (field, wire) {
            (1, 2) if point.is_none() => point = Some(r.bytes()?),
            (2, 2) if input.is_none() => input = Some(r.bytes()?),
            (3, 0) if max_out.is_none() => {
                max_out = Some(usize::try_from(r.varint()?).map_err(|_| WireError("max_out"))?);
            }
            (1..=3, _) => return Err(WireError("a known field repeated or mistyped")),
            _ => r.skip(wire)?,
        }
    }
    let input = input.unwrap_or_default();
    if input.len() > max_in {
        return Err(WireError("input over its bound"));
    }
    Ok(CallRequest {
        point: std::str::from_utf8(point.ok_or(WireError("no point"))?)
            .map_err(|_| WireError("point is not UTF-8"))?,
        input,
        max_out: max_out.unwrap_or(0),
    })
}

/// A plugin's answer to `Call`.
#[derive(Debug, PartialEq, Eq)]
pub struct CallResponse<'a> {
    /// The ABI status code without its sign.
    pub status: u32,
    /// The output of a successful call.
    pub output: &'a [u8],
    /// The plugin's text for a failure.
    pub detail: &'a [u8],
}

/// Reads a `CallResponse` whose output may be at most `max_out` bytes.
///
/// # Errors
///
/// [`WireError`] for a malformed message, a repeated or mistyped known
/// field, or an output over `max_out`.
pub fn parse_call_response(message: &[u8], max_out: usize) -> Result<CallResponse<'_>, WireError> {
    let mut r = Reader(message);
    let (mut status, mut output, mut detail) = (None, None, None);
    while let Some((field, wire)) = r.tag()? {
        match (field, wire) {
            (1, 0) if status.is_none() => {
                status = Some(u32::try_from(r.varint()?).map_err(|_| WireError("status"))?);
            }
            (2, 2) if output.is_none() => output = Some(r.bytes()?),
            (3, 2) if detail.is_none() => detail = Some(r.bytes()?),
            (1..=3, _) => return Err(WireError("a known field repeated or mistyped")),
            _ => r.skip(wire)?,
        }
    }
    let output = output.unwrap_or_default();
    if output.len() > max_out {
        return Err(WireError("output over the ceiling"));
    }
    Ok(CallResponse {
        status: status.unwrap_or(0),
        output,
        detail: detail.unwrap_or_default(),
    })
}

/// Reads a `DescribeResponse`: the manifest, at most [`MAX_MANIFEST_BYTES`].
///
/// # Errors
///
/// [`WireError`] for a malformed message or a manifest over its bound.
pub fn parse_describe_response(message: &[u8]) -> Result<&[u8], WireError> {
    let mut r = Reader(message);
    let mut manifest = None;
    while let Some((field, wire)) = r.tag()? {
        match (field, wire) {
            (1, 2) if manifest.is_none() => manifest = Some(r.bytes()?),
            (1, _) => return Err(WireError("a known field repeated or mistyped")),
            _ => r.skip(wire)?,
        }
    }
    let manifest = manifest.ok_or(WireError("no manifest"))?;
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(WireError("manifest over its bound"));
    }
    Ok(manifest)
}
