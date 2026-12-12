//! The directories a node's copies live in (docs/specs/ebs-accept, EA-vi
//! design P): this build keeps extents and pin logs under versioned names
//! an older build never lists, so a rolled-back binary on the same disk
//! neither uses, evicts nor deletes them. The first start of this build
//! moves an older build's directories under the new names.
//!
//! Builds before this one could hold `ebs` sets under the older names
//! (the switch came first), so nothing here removes an older build's pin
//! log: the extents move before the logs, so an older build started
//! after a crash between the two moves finds logs and no extents (it
//! copies again), never extents without their logs (which it would evict
//! first); and older logs beside this build's stop the start.

use std::io;
use std::path::Path;

/// The directory pairs moved, in order: each older name and the name this
/// build uses. The extents go first.
pub(super) const MOVES: [(&str, &str); 2] = [
    (super::OLD_SUBDIR, super::SUBDIR),
    (super::pin_log::OLD_SUBDIR, super::pin_log::SUBDIR),
];

/// Moves each older directory under `dir` to its versioned name when that
/// name is not there yet, syncing `dir` after each move. When both names
/// are there (an older build ran after this one), an older extents
/// directory is removed when no older pin log names its files, and an
/// older pin log beside this build's stops the start: which sets are
/// whose is not known. Returns the directories moved or removed.
///
/// # Errors
///
/// An older pin log stands beside this build's logs, or a directory could
/// not be read, moved or removed, or `dir` not synced.
pub(super) fn versioned(dir: &Path) -> io::Result<usize> {
    let (old_pins, new_pins) = (
        dir.join(super::pin_log::OLD_SUBDIR),
        dir.join(super::pin_log::SUBDIR),
    );
    if new_pins.exists() && has_file(&old_pins)? {
        // ALLOC: one message, the start then stops.
        return Err(io::Error::other(format!(
            "{} holds an older build's pin logs beside this build's {}: move one away",
            old_pins.display(),
            new_pins.display()
        )));
    }
    let mut changed = 0usize;
    for (old, new) in MOVES {
        let (old, new) = (dir.join(old), dir.join(new));
        if !old.is_dir() {
            continue;
        }
        if new.exists() {
            // No older log names its files, or the check above stopped.
            std::fs::remove_dir_all(&old)?;
        } else {
            std::fs::rename(&old, &new)?;
        }
        std::fs::File::open(dir)?.sync_all()?;
        changed = changed.saturating_add(1);
    }
    Ok(changed)
}

/// Whether `dir` holds any file; `false` when it is missing.
fn has_file(dir: &Path) -> io::Result<bool> {
    if !dir.is_dir() {
        return Ok(false);
    }
    // LIST: of the node's own pin directory, once at start; no S3 request.
    for entry in std::fs::read_dir(dir)? {
        if entry?.file_type()?.is_file() {
            return Ok(true);
        }
    }
    Ok(false)
}
