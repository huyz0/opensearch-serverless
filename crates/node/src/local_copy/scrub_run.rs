//! The scrub's pace and progress ([spec](../../../../docs/specs/ebs-scrub/SPEC.md)):
//! a tick adds the tick's share of the rate to an allowance of bytes and
//! walks while it lasts, a run's overdraft paid by the ticks after; the
//! cursor is kept in a small advisory file, written with a rename and
//! never synced, at most a minute after it moves, so a restart resumes
//! where the walk was and a torn or missing file starts the walk again.

use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use oss_blob::copy::NoPace;

use super::{Cursor, LocalCopies, Step};

/// Steps a tick takes at most, so a walk over runs no shard pins does not
/// hold the thread.
const STEPS_PER_TICK: u32 = 4_096;
/// Repairs a tick makes at most: a repair's reads and its GET are not
/// charged to the allowance, so a failing disk is repaired at this pace.
pub const REPAIRS_PER_TICK: u32 = 8;
/// Steps between cursor writes.
const SAVE_EVERY: u32 = 256;
/// The longest a moved cursor waits for its write, so a restart repeats
/// at most this much of a slow walk.
pub const SAVE_AFTER: Duration = Duration::from_secs(60);
/// The buffer the scrub reads through.
const BUFFER: usize = 64 << 10;
/// The most of a cursor file read: a blob key and two numbers.
const CURSOR_FILE_BYTES: usize = 4 << 10;

/// The scrub's state between ticks.
pub struct ScrubRun {
    cursor: Option<Cursor>,
    /// Bytes the scrub may read now; below zero, an overdraft.
    allowance: i64,
    unsaved: u32,
    /// When the cursor was last written, or the first tick.
    saved_at: Option<Instant>,
    /// The cursor last written, so an unmoved one is not written again.
    written: Option<Option<Cursor>>,
    file: Option<PathBuf>,
    buf: Vec<u8>,
}

impl ScrubRun {
    /// A run whose cursor is kept in `file`, resuming at the cursor it
    /// holds; `None` keeps it in memory only.
    #[must_use]
    pub fn new(file: Option<PathBuf>) -> Self {
        // ALLOC: one cursor file's bytes, once at start.
        let mut raw = vec![0u8; CURSOR_FILE_BYTES];
        let cursor = file.as_deref().and_then(|path| {
            let mut file = std::fs::File::open(path).ok()?;
            let mut filled = 0;
            while let Some(rest) = raw.get_mut(filled..).filter(|r| !r.is_empty()) {
                match file.read(rest).ok()? {
                    0 => break,
                    n => filled = filled.saturating_add(n),
                }
            }
            let text = std::str::from_utf8(raw.get(..filled)?).ok()?;
            let (key, rest) = text.strip_suffix('\n')?.split_once('\t')?;
            let (offset, len) = rest.split_once('\t')?;
            Some((key.to_owned(), offset.parse().ok()?, len.parse().ok()?))
        });
        Self {
            written: file.as_ref().map(|_| cursor.clone()),
            cursor,
            allowance: 0,
            unsaved: 0,
            saved_at: None,
            file,
            // ALLOC: one buffer a scrub, at start.
            buf: vec![0u8; BUFFER],
        }
    }

    /// Where the walk stands.
    #[must_use]
    pub fn cursor(&self) -> Option<&Cursor> {
        self.cursor.as_ref()
    }

    /// Writes the cursor to its file, unless it is the cursor last
    /// written: a temporary file renamed over it, not synced. A failure is
    /// ignored; the walk then starts over at the next start.
    pub fn save(&mut self, now: Instant) {
        self.unsaved = 0;
        self.saved_at = Some(now);
        let Some(path) = &self.file else {
            return;
        };
        if self.written.as_ref() == Some(&self.cursor) {
            return;
        }
        // ALLOC: one line a cursor write, at most once a minute or 256 steps.
        let text = match &self.cursor {
            Some((key, offset, len)) if !key.contains(['\t', '\n']) => {
                format!("{key}\t{offset}\t{len}\n")
            }
            _ => String::new(),
        };
        // ALLOC: the staged file's path, as above.
        let staged = path.with_extension("next");
        if std::fs::write(&staged, text).is_ok() && std::fs::rename(&staged, path).is_ok() {
            self.written = Some(self.cursor.clone());
        }
    }
}

impl LocalCopies {
    /// One tick of the scrub at `rate` bytes a second, `every` since the
    /// last: walks while the allowance lasts, repairs what it finds bad
    /// (at most [`REPAIRS_PER_TICK`]), and tries again the failed repairs
    /// due at `now`. Returns the bytes read. At rate 0 it walks nothing
    /// and keeps no allowance, but still retries the failed repairs: a
    /// missing extent stays wanted.
    pub fn scrub_tick(&self, run: &mut ScrubRun, rate: u64, every: Duration, now: Instant) -> u64 {
        let share = u128::from(rate).saturating_mul(every.as_millis()) / 1_000;
        let share = i64::try_from(share).unwrap_or(i64::MAX);
        run.allowance = run.allowance.saturating_add(share).min(share);
        let mut read = 0u64;
        let (mut steps, mut repairs) = (0u32, 0u32);
        while run.allowance > 0 && steps < STEPS_PER_TICK && repairs < REPAIRS_PER_TICK {
            steps = steps.saturating_add(1);
            let step = self.scrub_step(&mut run.cursor, &NoPace, &mut run.buf);
            run.unsaved = run.unsaved.saturating_add(1);
            match &step {
                Step::Clean { bytes } => {
                    read = read.saturating_add(*bytes);
                    let spent = i64::try_from(*bytes).unwrap_or(i64::MAX);
                    run.allowance = run.allowance.saturating_sub(spent);
                }
                Step::Bad { .. } => {
                    repairs = repairs.saturating_add(1);
                    self.scrub_repair(&step, now, &mut run.buf);
                }
                Step::Skipped => {}
                Step::Ended => {
                    run.save(now);
                    break;
                }
            }
            if run.unsaved >= SAVE_EVERY {
                run.save(now);
            }
        }
        let since = *run.saved_at.get_or_insert(now);
        if run.unsaved > 0 && now.saturating_duration_since(since) >= SAVE_AFTER {
            run.save(now);
        }
        self.scrub_retry(now, &mut run.buf);
        read
    }
}
