//! The seam a plugin registers scheduled jobs through: `schedule.put`,
//! `schedule.get` and `schedule.delete`, and the bytes of the `job_run` call
//! the host makes once per slot (docs/specs/job-framework, AC-17;
//! [ADR 0103](../../../docs/adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md),
//! section 3).
//!
//! A job is data: a kind the manifest declared, an id and a period. The
//! plugin never gets a thread, a timer, the registry or the claim.
//! [`ScheduleSink`] is the node's side; the bytes are the codec below, so
//! every tier calls the same operations, and [`ScheduleBackend`] serves them
//! from a `ScheduleSink` and hands every other operation to the backend behind
//! it.

use std::sync::Arc;

use crate::host::{Backend, HostError, Who};
use crate::meta_topics::MAX_NAME_BYTES as MAX_KIND_BYTES;
use crate::rest::CodecError;

const VERSION: u8 = 1;
/// The most bytes of a job id.
pub const MAX_ID_BYTES: usize = 512;
/// The most bytes of a tenant id in a `job_run` call.
pub const MAX_TENANT_BYTES: usize = 256;

/// The node's side of the `schedule.*` operations, for the plugin and tenant
/// `who` names.
pub trait ScheduleSink: Send + Sync {
    /// Registers job `id` of `kind` to run every `interval_s` seconds,
    /// replacing one with the same id.
    ///
    /// # Errors
    ///
    /// `Invalid` for a kind the manifest did not declare or a period under its
    /// floor; `Budget` at the kind's job limit.
    fn put(&self, who: &Who<'_>, kind: &str, id: &str, interval_s: u32) -> Result<(), HostError>;

    /// Forgets job `id` of `kind`; forgetting one that is not there is not an
    /// error.
    ///
    /// # Errors
    ///
    /// `Invalid` for a kind the manifest did not declare.
    fn delete(&self, who: &Who<'_>, kind: &str, id: &str) -> Result<(), HostError>;

    /// The period of job `id` of `kind`.
    ///
    /// # Errors
    ///
    /// `Invalid` for a job that is not there.
    fn get(&self, who: &Who<'_>, kind: &str, id: &str) -> Result<u32, HostError>;
}

/// One call of the `job_run` point: the job and the slot it runs for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRun {
    /// The kind the job was registered under.
    pub kind: String,
    /// The tenant that holds the job.
    pub tenant: String,
    /// The job's id.
    pub id: String,
    /// The slot's first millisecond, since the epoch.
    pub slot_start_ms: u64,
    /// The slot's end, after its start.
    pub slot_end_ms: u64,
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], CodecError> {
    if bytes.len() < n {
        return Err(CodecError::Short);
    }
    let (head, rest) = bytes.split_at(n);
    *bytes = rest;
    Ok(head)
}

fn get_u16(bytes: &mut &[u8]) -> Result<u16, CodecError> {
    let mut a = [0_u8; 2];
    a.copy_from_slice(take(bytes, 2)?);
    Ok(u16::from_le_bytes(a))
}

fn get_u32(bytes: &mut &[u8]) -> Result<u32, CodecError> {
    let mut a = [0_u8; 4];
    a.copy_from_slice(take(bytes, 4)?);
    Ok(u32::from_le_bytes(a))
}

fn get_u64(bytes: &mut &[u8]) -> Result<u64, CodecError> {
    let mut a = [0_u8; 8];
    a.copy_from_slice(take(bytes, 8)?);
    Ok(u64::from_le_bytes(a))
}

fn get_str(bytes: &mut &[u8], max: usize) -> Result<String, CodecError> {
    let n = usize::from(get_u16(bytes)?);
    if n > max {
        return Err(CodecError::Bound);
    }
    // ALLOC: at most `max` bytes, checked above.
    std::str::from_utf8(take(bytes, n)?)
        .map(str::to_owned)
        .map_err(|_| CodecError::Text)
}

fn start(bytes: &[u8]) -> Result<&[u8], CodecError> {
    let mut i = bytes;
    if take(&mut i, 1)?.first().copied() != Some(VERSION) {
        return Err(CodecError::Version);
    }
    Ok(i)
}

fn end<T>(rest: &[u8], value: T) -> Result<T, CodecError> {
    if rest.is_empty() {
        Ok(value)
    } else {
        Err(CodecError::Trailing)
    }
}

/// A `schedule.put` call's bytes.
pub fn encode_put(kind: &str, id: &str, interval_s: u32) -> Vec<u8> {
    // ALLOC: one call's bytes, bounded by the ceilings on the host.
    let mut out = vec![VERSION];
    put_str(&mut out, kind);
    put_str(&mut out, id);
    out.extend_from_slice(&interval_s.to_le_bytes());
    out
}

/// A `schedule.put` call from bytes: the kind, the id and the period.
///
/// # Errors
///
/// Bytes that are not a call, or a zero period.
pub fn decode_put(bytes: &[u8]) -> Result<(String, String, u32), CodecError> {
    let mut i = start(bytes)?;
    let kind = get_str(&mut i, MAX_KIND_BYTES)?;
    let id = get_str(&mut i, MAX_ID_BYTES)?;
    let interval = get_u32(&mut i)?;
    if interval == 0 {
        return Err(CodecError::Value);
    }
    end(i, (kind, id, interval))
}

/// A `schedule.get` or `schedule.delete` call's bytes.
pub fn encode_key(kind: &str, id: &str) -> Vec<u8> {
    // ALLOC: one call's bytes, bounded by the ceilings on the host.
    let mut out = vec![VERSION];
    put_str(&mut out, kind);
    put_str(&mut out, id);
    out
}

/// A `schedule.get` or `schedule.delete` call from bytes: the kind and the id.
///
/// # Errors
///
/// Bytes that are not a call.
pub fn decode_key(bytes: &[u8]) -> Result<(String, String), CodecError> {
    let mut i = start(bytes)?;
    let kind = get_str(&mut i, MAX_KIND_BYTES)?;
    let id = get_str(&mut i, MAX_ID_BYTES)?;
    end(i, (kind, id))
}

/// A `schedule.get` answer's bytes.
pub fn encode_interval(interval_s: u32) -> Vec<u8> {
    let mut out = vec![VERSION];
    out.extend_from_slice(&interval_s.to_le_bytes());
    out
}

/// A `schedule.get` answer from bytes.
///
/// # Errors
///
/// Bytes that are not an answer.
pub fn decode_interval(bytes: &[u8]) -> Result<u32, CodecError> {
    let mut i = start(bytes)?;
    let n = get_u32(&mut i)?;
    end(i, n)
}

/// A `job_run` call's bytes.
pub fn encode_run(run: &JobRun) -> Vec<u8> {
    // ALLOC: one call's bytes, bounded by the ceilings on the host.
    let mut out = vec![VERSION];
    put_str(&mut out, &run.kind);
    put_str(&mut out, &run.tenant);
    put_str(&mut out, &run.id);
    out.extend_from_slice(&run.slot_start_ms.to_le_bytes());
    out.extend_from_slice(&run.slot_end_ms.to_le_bytes());
    out
}

/// A `job_run` call from bytes.
///
/// # Errors
///
/// Bytes that are not a call, or a slot that ends no later than it starts.
pub fn decode_run(bytes: &[u8]) -> Result<JobRun, CodecError> {
    let mut i = start(bytes)?;
    let kind = get_str(&mut i, MAX_KIND_BYTES)?;
    let tenant = get_str(&mut i, MAX_TENANT_BYTES)?;
    let id = get_str(&mut i, MAX_ID_BYTES)?;
    let slot_start_ms = get_u64(&mut i)?;
    let slot_end_ms = get_u64(&mut i)?;
    if slot_end_ms <= slot_start_ms {
        return Err(CodecError::Value);
    }
    end(
        i,
        JobRun {
            kind,
            tenant,
            id,
            slot_start_ms,
            slot_end_ms,
        },
    )
}

/// Serves `schedule.*` from a [`ScheduleSink`] and every other operation from
/// `rest`.
pub struct ScheduleBackend {
    sink: Arc<dyn ScheduleSink>,
    rest: Arc<dyn Backend>,
}

impl ScheduleBackend {
    /// A backend scheduling through `sink`, deferring the rest to `rest`.
    pub fn new(sink: Arc<dyn ScheduleSink>, rest: Arc<dyn Backend>) -> Self {
        Self { sink, rest }
    }
}

impl Backend for ScheduleBackend {
    fn supports(&self, capability: &crate::Capability) -> bool {
        matches!(capability, crate::Capability::Schedule) || self.rest.supports(capability)
    }

    fn call(&self, who: &Who<'_>, op: &str, input: &[u8]) -> Result<Vec<u8>, HostError> {
        match op {
            "schedule.put" => {
                let (kind, id, interval) = decode_put(input).map_err(|_| HostError::Invalid)?;
                self.sink.put(who, &kind, &id, interval)?;
                Ok(Vec::new())
            }
            "schedule.delete" => {
                let (kind, id) = decode_key(input).map_err(|_| HostError::Invalid)?;
                self.sink.delete(who, &kind, &id)?;
                Ok(Vec::new())
            }
            "schedule.get" => {
                let (kind, id) = decode_key(input).map_err(|_| HostError::Invalid)?;
                Ok(encode_interval(self.sink.get(who, &kind, &id)?))
            }
            _ => self.rest.call(who, op, input),
        }
    }
}
