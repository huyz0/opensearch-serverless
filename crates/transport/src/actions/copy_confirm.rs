//! The copy confirmation (docs/specs/ebs-copy-confirm): in EBS mode a
//! writer asks a holder to copy a commit's files and confirm, before it
//! publishes the commit (`internal:serverless/copy/confirm`).
//!
//! Only Rust nodes speak it; a Java node answers it with an unknown-action
//! refusal. A request names the shard, the commit (its term and the
//! register generation it is published over), whether its files are the
//! commit's whole list or add to a base commit the holder holds (the
//! `OVER` flag), optionally the index's name (the `NAMED` flag, at most
//! [`MAX_CONFIRM_NAME_BYTES`]; any other flag is refused, so a later
//! meaning fails loudly on an older node: holders are upgraded before
//! writers), and at most [`MAX_CONFIRM_FILES`] extents of blobs within
//! [`MAX_CONFIRM_BYTES`]; [`split_files`] cuts a larger commit into
//! requests. A confirmation names the holder's process, so the writer
//! counts it only while that process's lease is live; the holder's zone
//! comes from its lease, never from the answer.

mod files;

pub use files::{CopyFile, file_bytes, split_files};

use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/copy/confirm`.
pub const COPY_CONFIRM_ACTION: &str = "internal:serverless/copy/confirm";

/// The most files one request names.
pub const MAX_CONFIRM_FILES: usize = 256;

/// The most bytes one request's files take by [`file_bytes`], so a
/// request with its header fits a 64 KiB peer call.
pub const MAX_CONFIRM_BYTES: usize = 60 << 10;

/// The longest blob key a request names.
pub const MAX_CONFIRM_KEY_BYTES: usize = 1024;

/// The longest index uuid a request names.
pub const MAX_CONFIRM_UUID_BYTES: usize = 64;

/// The longest index name a request names.
pub const MAX_CONFIRM_NAME_BYTES: usize = 255;

/// The most source nodes one request names.
pub const MAX_CONFIRM_SOURCES: usize = 8;

/// The longest source node id a request names.
pub const MAX_CONFIRM_SOURCE_BYTES: usize = 64;

/// The request header, and its value, a request with the bulk mark is sent
/// with, so a holder queues it on its bulk lane before reading it.
pub const BULK_LANE_HEADER: (&str, &str) = ("_serverless_copy_lane", "bulk");

/// The message of the failure a holder answers a request it cannot read,
/// among them one carrying a flag it does not know: an asker that sent the
/// deadline or the bulk mark asks again without them.
pub const MALFORMED_CONFIRM: &str = "malformed copy confirm";

/// The wire flag of a request whose files add to a base commit, whose term
/// and generation follow the flags.
const FLAG_OVER: i64 = 1;

/// The wire flag of a request that names its index, after the base.
const FLAG_NAMED: i64 = 2;

/// The wire flag of a release: the commit at the request's key is
/// published, so the holder lets go of every set below its generation. It
/// carries no base and no files.
const FLAG_RELEASE: i64 = 4;

/// Flag: the asker's wait, in milliseconds from the holder taking the
/// request off the wire, follows the name.
const FLAG_DEADLINE: i64 = 8;

/// Flag: a drain's or a repair's ask for a whole commit.
const FLAG_BULK: i64 = 16;

/// Flag: the files are copied from the source nodes that follow the
/// deadline, in the asker's order, and never from the object store (an
/// index on node disks, docs/specs/ebs-accept).
const FLAG_SOURCES: i64 = 32;

const CONFIRMED: u8 = 0;
const REFUSED: u8 = 1;

/// A writer's request to copy a commit's files and confirm.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyConfirmRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The index's uuid.
    pub index_uuid: String,
    /// The index's name, at most [`MAX_CONFIRM_NAME_BYTES`]: a holder keeps
    /// it with its pins, so a drain can find the shard's register. `None`
    /// from a writer that does not send it.
    pub index_name: Option<String>,
    /// The shard's number.
    pub shard: u32,
    /// The writer's term.
    pub term: u64,
    /// The commit register's generation the commit is published over.
    pub generation: u64,
    /// `None`: the files are the commit's whole list, or one part of it.
    /// `Some((term, generation))`: they are the files the commit adds to
    /// that base commit, which the holder must hold.
    pub base: Option<(u64, u64)>,
    /// The extents, at most [`MAX_CONFIRM_FILES`].
    pub files: Vec<CopyFile>,
    /// A release, not a copy: the commit at `term` and `generation` is
    /// published, and the holder lets go of every set below `generation`.
    /// No base and no files go with it.
    pub release: bool,
    /// How long the asker waits for the answer, in milliseconds from the
    /// holder taking the request off the wire: a holder that reaches it
    /// later answers [`Refusal::Expired`] and copies nothing. `None`: the
    /// asker waits as long as the holder takes. Sent only to a holder that
    /// reads it: an older one refuses the request as malformed.
    pub deadline_millis: Option<u64>,
    /// A drain's or a repair's ask for a whole commit, which a holder may
    /// queue apart from writers' asks. Sent only as `deadline_millis` is.
    pub bulk: bool,
    /// The nodes to copy the files from, best first, at most
    /// [`MAX_CONFIRM_SOURCES`] ids of at most [`MAX_CONFIRM_SOURCE_BYTES`]:
    /// an index on node disks, whose files a holder copies from these and
    /// never from the object store. Empty: copied from the object store. A
    /// holder that does not read it refuses the request as malformed.
    pub sources: Vec<String>,
}

/// Why a holder did not confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The holder is draining and confirms no copies.
    Draining,
    /// Another process owns the holder's holdings record.
    NotOwned,
    /// The holder's own lease is not self-valid.
    NotValid,
    /// The holder has no capacity now; asking again may succeed.
    Busy,
    /// A file could not be copied.
    CopyFailed,
    /// EBS mode is off on the holder.
    Off,
    /// The holder's disk is past its watermark: ask another node.
    NoRoom,
    /// The request is from a deposed writer or for a superseded commit.
    Stale,
    /// The base is not the commit the holder holds: send the whole list.
    NeedWhole,
    /// The request waited on the holder past the asker's deadline: nothing
    /// was copied.
    Expired,
    /// No source the request named held a run of its files (answered
    /// only to a request naming sources): nothing was read from the object
    /// store.
    NoPeerCopy,
}

impl Refusal {
    const ALL: [Self; 11] = [
        Self::Draining,
        Self::NotOwned,
        Self::NotValid,
        Self::Busy,
        Self::CopyFailed,
        Self::Off,
        Self::NoRoom,
        Self::Stale,
        Self::NeedWhole,
        Self::Expired,
        Self::NoPeerCopy,
    ];

    fn code(self) -> u8 {
        match self {
            Self::Draining => 0,
            Self::NotOwned => 1,
            Self::NotValid => 2,
            Self::Busy => 3,
            Self::CopyFailed => 4,
            Self::Off => 5,
            Self::NoRoom => 6,
            Self::Stale => 7,
            Self::NeedWhole => 8,
            Self::Expired => 9,
            Self::NoPeerCopy => 10,
        }
    }

    fn of(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.code() == code)
    }
}

/// What a holder answered. An answer that does not read, an unknown
/// reason included, counts for nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyConfirmResponse {
    /// The files are on the holder's disk, fsynced, and the shard is in
    /// its holdings record.
    Confirmed {
        /// The process that confirmed.
        ephemeral_id: String,
    },
    /// Nothing to count.
    Refused(Refusal),
}

fn check_len(text: &str, max: usize) -> Result<(), WireError> {
    if text.len() > max {
        return Err(WireError::too_large("a copy confirm name", max, text.len()));
    }
    Ok(())
}

/// Checks a request's sources: at most [`MAX_CONFIRM_SOURCES`], each not
/// empty and at most [`MAX_CONFIRM_SOURCE_BYTES`].
fn check_sources(sources: &[String]) -> Result<(), WireError> {
    if sources.len() > MAX_CONFIRM_SOURCES {
        return Err(WireError::too_large(
            "a copy confirm request's sources",
            MAX_CONFIRM_SOURCES,
            sources.len(),
        ));
    }
    for source in sources {
        if source.is_empty() {
            return Err(WireError::malformed(
                "a copy confirm request",
                "a source is not empty",
            ));
        }
        check_len(source, MAX_CONFIRM_SOURCE_BYTES)?;
    }
    Ok(())
}

/// Reads a request's sources: a count of one to [`MAX_CONFIRM_SOURCES`],
/// then each id.
fn read_sources(input: &mut Input<'_>) -> Result<Vec<String>, WireError> {
    const WHAT: &str = "a copy confirm request";
    let count = usize::try_from(input.vint(WHAT)?)
        .map_err(|_| WireError::malformed(WHAT, "a count is not negative"))?;
    if count == 0 {
        return Err(WireError::malformed(WHAT, "the sources flag names one"));
    }
    if count > MAX_CONFIRM_SOURCES {
        return Err(WireError::too_large(WHAT, MAX_CONFIRM_SOURCES, count));
    }
    // ALLOC: at most MAX_CONFIRM_SOURCES ids, checked above.
    let mut sources = Vec::with_capacity(count);
    for _ in 0..count {
        sources.push(input.string(WHAT)?);
    }
    check_sources(&sources)?;
    Ok(sources)
}

/// Checks an index name: not empty, at most [`MAX_CONFIRM_NAME_BYTES`].
fn check_name(name: &str) -> Result<(), WireError> {
    if name.is_empty() {
        return Err(WireError::malformed(
            "a copy confirm request",
            "an index name is not empty",
        ));
    }
    check_len(name, MAX_CONFIRM_NAME_BYTES)
}

fn write_u64(out: &mut Output<'_>, value: u64, what: &'static str) -> Result<(), WireError> {
    let value = i64::try_from(value)
        .map_err(|_| WireError::too_large(what, i64::MAX as usize, usize::MAX))?;
    out.vlong(value)
}

fn read_u64(input: &mut Input<'_>, what: &'static str) -> Result<u64, WireError> {
    u64::try_from(input.vlong(what)?)
        .map_err(|_| WireError::malformed(what, "a number is not negative"))
}

impl CopyConfirmRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for more than [`MAX_CONFIRM_FILES`] files, a
    /// uuid, index name or key past its bound, a number past `i64::MAX`, or
    /// past the writer's limit; [`WireError::Malformed`] for an empty index
    /// name, or a release with a base or files.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        const WHAT: &str = "a copy confirm request";
        if self.release && (self.base.is_some() || !self.files.is_empty()) {
            return Err(WireError::malformed(
                WHAT,
                "a release has no base and no files",
            ));
        }
        if self.release && !self.sources.is_empty() {
            return Err(WireError::malformed(WHAT, "a release names no sources"));
        }
        if self.files.len() > MAX_CONFIRM_FILES {
            return Err(WireError::too_large(
                WHAT,
                MAX_CONFIRM_FILES,
                self.files.len(),
            ));
        }
        check_sources(&self.sources)?;
        check_len(&self.index_uuid, MAX_CONFIRM_UUID_BYTES)?;
        self.parent.write(out)?;
        out.string(&self.index_uuid)?;
        out.vlong(i64::from(self.shard))?;
        write_u64(out, self.term, WHAT)?;
        write_u64(out, self.generation, WHAT)?;
        let named = if self.index_name.is_some() {
            FLAG_NAMED
        } else {
            0
        };
        let over = if self.base.is_some() { FLAG_OVER } else { 0 };
        let release = if self.release { FLAG_RELEASE } else { 0 };
        let deadline = if self.deadline_millis.is_some() {
            FLAG_DEADLINE
        } else {
            0
        };
        let bulk = if self.bulk { FLAG_BULK } else { 0 };
        let sources = if self.sources.is_empty() {
            0
        } else {
            FLAG_SOURCES
        };
        out.vlong(named | over | release | deadline | bulk | sources)?;
        if let Some((term, generation)) = self.base {
            write_u64(out, term, WHAT)?;
            write_u64(out, generation, WHAT)?;
        }
        if let Some(name) = &self.index_name {
            check_name(name)?;
            out.string(name)?;
        }
        if let Some(millis) = self.deadline_millis {
            write_u64(out, millis, WHAT)?;
        }
        if !self.sources.is_empty() {
            // At most MAX_CONFIRM_SOURCES, checked above.
            out.vint(i32::try_from(self.sources.len()).unwrap_or(i32::MAX))?;
            for source in &self.sources {
                out.string(source)?;
            }
        }
        // The count is at most 256, so it fits.
        out.vint(i32::try_from(self.files.len()).unwrap_or(i32::MAX))?;
        for file in &self.files {
            check_len(&file.key, MAX_CONFIRM_KEY_BYTES)?;
            out.string(&file.key)?;
            write_u64(out, file.offset, WHAT)?;
            write_u64(out, file.len, WHAT)?;
        }
        Ok(())
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for more than [`MAX_CONFIRM_FILES`] files or
    /// a uuid, index name or key past its bound; [`WireError::Malformed`]
    /// for a negative number, a shard past 32 bits, an unknown flag, the
    /// name flag with a missing or empty name, a release with a base or
    /// files, or bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a copy confirm request";
        let parent = TaskId::read(input)?;
        let index_uuid = input.string(WHAT)?;
        check_len(&index_uuid, MAX_CONFIRM_UUID_BYTES)?;
        let shard = u32::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a shard fits 32 bits"))?;
        let term = read_u64(input, WHAT)?;
        let generation = read_u64(input, WHAT)?;
        let flags = input.vlong(WHAT)?;
        let known =
            FLAG_OVER | FLAG_NAMED | FLAG_RELEASE | FLAG_DEADLINE | FLAG_BULK | FLAG_SOURCES;
        if flags & !known != 0 {
            return Err(WireError::malformed(
                WHAT,
                "only the base, name, release, deadline, bulk and sources flags are defined",
            ));
        }
        let release = flags & FLAG_RELEASE != 0;
        if release && flags & FLAG_OVER != 0 {
            return Err(WireError::malformed(WHAT, "a release has no base"));
        }
        if release && flags & FLAG_SOURCES != 0 {
            return Err(WireError::malformed(WHAT, "a release names no sources"));
        }
        let base = if flags & FLAG_OVER == 0 {
            None
        } else {
            Some((read_u64(input, WHAT)?, read_u64(input, WHAT)?))
        };
        let index_name = if flags & FLAG_NAMED == 0 {
            None
        } else {
            let name = input.string(WHAT)?;
            check_name(&name)?;
            Some(name)
        };
        let deadline_millis = if flags & FLAG_DEADLINE == 0 {
            None
        } else {
            Some(read_u64(input, WHAT)?)
        };
        let sources = if flags & FLAG_SOURCES == 0 {
            // ALLOC: none: an empty vector does not allocate.
            Vec::new()
        } else {
            read_sources(input)?
        };
        let count = usize::try_from(input.vint(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a count is not negative"))?;
        if count > MAX_CONFIRM_FILES {
            return Err(WireError::too_large(WHAT, MAX_CONFIRM_FILES, count));
        }
        if release && count > 0 {
            return Err(WireError::malformed(WHAT, "a release has no files"));
        }
        // ALLOC: at most `MAX_CONFIRM_FILES` files, checked above.
        let mut files = Vec::with_capacity(count);
        for _ in 0..count {
            let key = input.string(WHAT)?;
            check_len(&key, MAX_CONFIRM_KEY_BYTES)?;
            let offset = read_u64(input, WHAT)?;
            let len = read_u64(input, WHAT)?;
            files.push(CopyFile { key, offset, len });
        }
        input.finish(WHAT)?;
        Ok(Self {
            parent,
            index_uuid,
            index_name,
            shard,
            term,
            generation,
            base,
            files,
            release,
            deadline_millis,
            bulk: flags & FLAG_BULK != 0,
            sources,
        })
    }
}

impl CopyConfirmResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Confirmed { ephemeral_id } => {
                out.byte(CONFIRMED)?;
                out.string(ephemeral_id)
            }
            Self::Refused(reason) => {
                out.byte(REFUSED)?;
                out.byte(reason.code())
            }
        }
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for an unknown outcome or reason, or bytes
    /// left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a copy confirm answer";
        let answer = match input.byte(WHAT)? {
            CONFIRMED => Self::Confirmed {
                ephemeral_id: input.string(WHAT)?,
            },
            REFUSED => {
                let reason = Refusal::of(input.byte(WHAT)?)
                    .ok_or(WireError::malformed(WHAT, "an unknown reason"))?;
                Self::Refused(reason)
            }
            _ => return Err(WireError::malformed(WHAT, "an unknown outcome")),
        };
        input.finish(WHAT)?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests;
