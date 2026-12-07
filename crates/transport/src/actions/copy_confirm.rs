//! The copy confirmation (docs/specs/ebs-copy-confirm): in EBS mode a
//! writer asks a holder to copy a commit's files and confirm, before it
//! publishes the commit (`internal:serverless/copy/confirm`).
//!
//! Only Rust nodes speak it; a Java node answers it with an unknown-action
//! refusal. A request names the shard, the commit (its term and the
//! register generation it is published over), whether its files are the
//! commit's whole list or add to a base commit the holder holds (a flag;
//! any other flag is refused, so a later meaning fails loudly on an older
//! node), and at most [`MAX_CONFIRM_FILES`] extents of blobs within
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

/// The wire flag of a request whose files add to a base commit, whose term
/// and generation follow the flags.
const FLAG_OVER: i64 = 1;

const CONFIRMED: u8 = 0;
const REFUSED: u8 = 1;

/// A writer's request to copy a commit's files and confirm.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyConfirmRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The index's uuid.
    pub index_uuid: String,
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
}

impl Refusal {
    const ALL: [Self; 9] = [
        Self::Draining,
        Self::NotOwned,
        Self::NotValid,
        Self::Busy,
        Self::CopyFailed,
        Self::Off,
        Self::NoRoom,
        Self::Stale,
        Self::NeedWhole,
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
    /// uuid or key past its bound, a number past `i64::MAX`, or past the
    /// writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        const WHAT: &str = "a copy confirm request";
        if self.files.len() > MAX_CONFIRM_FILES {
            return Err(WireError::too_large(
                WHAT,
                MAX_CONFIRM_FILES,
                self.files.len(),
            ));
        }
        check_len(&self.index_uuid, MAX_CONFIRM_UUID_BYTES)?;
        self.parent.write(out)?;
        out.string(&self.index_uuid)?;
        out.vlong(i64::from(self.shard))?;
        write_u64(out, self.term, WHAT)?;
        write_u64(out, self.generation, WHAT)?;
        match self.base {
            None => out.vlong(0)?,
            Some((term, generation)) => {
                out.vlong(FLAG_OVER)?;
                write_u64(out, term, WHAT)?;
                write_u64(out, generation, WHAT)?;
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
    /// a uuid or key past its bound; [`WireError::Malformed`] for a
    /// negative number, a shard past 32 bits, an unknown flag, or bytes
    /// left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a copy confirm request";
        let parent = TaskId::read(input)?;
        let index_uuid = input.string(WHAT)?;
        check_len(&index_uuid, MAX_CONFIRM_UUID_BYTES)?;
        let shard = u32::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a shard fits 32 bits"))?;
        let term = read_u64(input, WHAT)?;
        let generation = read_u64(input, WHAT)?;
        let base = match input.vlong(WHAT)? {
            0 => None,
            FLAG_OVER => Some((read_u64(input, WHAT)?, read_u64(input, WHAT)?)),
            _ => return Err(WireError::malformed(WHAT, "only the base flag is defined")),
        };
        let count = usize::try_from(input.vint(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a count is not negative"))?;
        if count > MAX_CONFIRM_FILES {
            return Err(WireError::too_large(WHAT, MAX_CONFIRM_FILES, count));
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
            shard,
            term,
            generation,
            base,
            files,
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
mod tests {
    use super::*;

    fn bytes_of(write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>) -> Vec<u8> {
        let mut bytes = Vec::new();
        write(&mut Output::new(&mut bytes, 1 << 20)).unwrap();
        bytes
    }

    fn file(i: usize, key_len: usize) -> CopyFile {
        let mut key = format!("segments/i#uuid#7/t=3/b{i}-");
        key.extend(std::iter::repeat_n('k', key_len.saturating_sub(key.len())));
        CopyFile {
            key,
            offset: u64::MAX >> 1,
            len: u64::MAX >> 1,
        }
    }

    fn request(files: Vec<CopyFile>) -> CopyConfirmRequest {
        CopyConfirmRequest {
            parent: TaskId::default(),
            index_uuid: "u".repeat(MAX_CONFIRM_UUID_BYTES),
            shard: u32::MAX,
            term: u64::MAX >> 1,
            generation: u64::MAX >> 1,
            base: Some((u64::MAX >> 1, u64::MAX >> 1)),
            files,
        }
    }

    /// A request's header and its file count, then `rest` written after.
    fn forged(
        uuid: &str,
        shard: i64,
        flags: i64,
        count: i32,
        rest: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    ) -> Vec<u8> {
        bytes_of(|out| {
            TaskId::default().write(out)?;
            out.string(uuid)?;
            out.vlong(shard)?;
            out.vlong(0)?;
            out.vlong(0)?;
            out.vlong(flags)?;
            out.vint(count)?;
            rest(out)
        })
    }

    fn reads(bytes: &[u8]) -> Result<CopyConfirmRequest, WireError> {
        CopyConfirmRequest::read(&mut Input::new(bytes))
    }

    // docs/specs/ebs-copy-confirm AC-1
    #[test]
    fn a_split_commit_fits_its_peer_calls_and_round_trips() {
        for (count, key_len) in [(1000, 30), (300, MAX_CONFIRM_KEY_BYTES), (1, 1)] {
            let files: Vec<CopyFile> = (0..count).map(|i| file(i, key_len)).collect();
            let batches = split_files(files.clone());
            assert_eq!(batches.concat(), files, "in order, nothing lost");
            for batch in batches {
                assert!(!batch.is_empty() && batch.len() <= MAX_CONFIRM_FILES);
                let request = request(batch);
                let bytes = bytes_of(|out| request.write(out));
                assert!(
                    bytes.len() <= 64 << 10,
                    "{} bytes for {key_len}-byte keys",
                    bytes.len()
                );
                assert_eq!(reads(&bytes).unwrap(), request);
            }
        }
        assert_eq!(
            split_files((0..600).map(|i| file(i, 10)).collect()).len(),
            3,
            "by count"
        );
        assert_eq!(
            split_files((0..120).map(|i| file(i, MAX_CONFIRM_KEY_BYTES)).collect()).len(),
            3,
            "by bytes: 59 keys of 1 KiB a request"
        );
        assert!(split_files(Vec::new()).is_empty());
    }

    // docs/specs/ebs-copy-confirm AC-1
    #[test]
    fn bad_requests_are_refused_written_or_read() {
        let mut sink = Vec::new();
        let mut out = Output::new(&mut sink, 1 << 20);
        let over = request((0..=MAX_CONFIRM_FILES).map(|i| file(i, 10)).collect());
        assert!(matches!(
            over.write(&mut out),
            Err(WireError::TooLarge { .. })
        ));
        let long_key = request(vec![file(0, MAX_CONFIRM_KEY_BYTES + 1)]);
        assert!(matches!(
            long_key.write(&mut out),
            Err(WireError::TooLarge { .. })
        ));
        let long_uuid = CopyConfirmRequest {
            index_uuid: "u".repeat(MAX_CONFIRM_UUID_BYTES + 1),
            ..request(Vec::new())
        };
        assert!(matches!(
            long_uuid.write(&mut out),
            Err(WireError::TooLarge { .. })
        ));
        let huge = CopyConfirmRequest {
            term: u64::MAX,
            ..request(Vec::new())
        };
        assert!(huge.write(&mut out).is_err());

        let no_files = |_: &mut Output<'_>| Ok(());
        assert!(reads(&forged("u", 0, 0, 0, no_files)).is_ok());
        let over = forged("u", 0, FLAG_OVER, 0, no_files);
        assert!(reads(&over).is_err(), "the base flag without its base");
        let whole = CopyConfirmRequest {
            base: None,
            ..request(Vec::new())
        };
        assert_eq!(reads(&bytes_of(|out| whole.write(out))).unwrap(), whole);
        assert!(matches!(
            reads(&forged("u", 0, 0, 257, no_files)),
            Err(WireError::TooLarge { .. })
        ));
        let uuid = "u".repeat(MAX_CONFIRM_UUID_BYTES + 1);
        assert!(matches!(
            reads(&forged(&uuid, 0, 0, 0, no_files)),
            Err(WireError::TooLarge { .. })
        ));
        assert!(
            reads(&forged("u", i64::from(u32::MAX) + 1, 0, 0, no_files)).is_err(),
            "a shard past 32 bits"
        );
        assert!(
            matches!(
                reads(&forged("u", 0, 2, 0, no_files)),
                Err(WireError::Malformed { .. })
            ),
            "an unknown flag"
        );
        assert!(
            reads(&forged("u", 0, 0, -1, no_files)).is_err(),
            "a negative count"
        );
        let key = "k".repeat(MAX_CONFIRM_KEY_BYTES + 1);
        let long = forged("u", 0, 0, 1, |out| {
            out.string(&key)?;
            out.vlong(0)?;
            out.vlong(0)
        });
        assert!(matches!(reads(&long), Err(WireError::TooLarge { .. })));
        let mut trailing = bytes_of(|out| request(vec![file(0, 10)]).write(out));
        trailing.push(0);
        assert!(reads(&trailing).is_err());
    }

    // docs/specs/ebs-copy-confirm AC-1
    #[test]
    fn each_answer_round_trips_and_unknown_ones_are_refused() {
        let mut answers = vec![CopyConfirmResponse::Confirmed {
            ephemeral_id: "e1".to_owned(),
        }];
        answers.extend(Refusal::ALL.into_iter().map(CopyConfirmResponse::Refused));
        for answer in answers {
            let bytes = bytes_of(|out| answer.write(out));
            assert_eq!(
                CopyConfirmResponse::read(&mut Input::new(&bytes)).unwrap(),
                answer
            );
            let mut trailing = bytes.clone();
            trailing.push(0);
            assert!(CopyConfirmResponse::read(&mut Input::new(&trailing)).is_err());
        }
        assert_eq!(
            Refusal::ALL.map(Refusal::code),
            [0, 1, 2, 3, 4, 5, 6, 7, 8],
            "codes are pinned"
        );
        for bad in [[2u8, 0], [REFUSED, 9]] {
            assert!(
                CopyConfirmResponse::read(&mut Input::new(&bad)).is_err(),
                "{bad:?}"
            );
        }
    }
}
