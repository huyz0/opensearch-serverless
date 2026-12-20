//! Compaction: the live entries of one mostly-dead segment copied forward
//! into the current one, synced, so the old segment can be deleted.
//! Runs in the group leader with nothing staged; bounded by a quarter of a
//! segment's bytes a pass.

use std::io;

use crate::codec::{self, Record};
use crate::journal::Journal;
use crate::state::State;

/// Compacts one segment, if one is worth it; its entries are synced at
/// their new place before this returns.
///
/// # Errors
/// The disk failed: the journal must be treated as broken.
pub(crate) fn one(journal: &mut Journal, state: &mut State) -> io::Result<()> {
    let Some(seg) = journal.compactable(state) else {
        return Ok(());
    };
    let Some(file) = journal.segs.get(&seg).cloned() else {
        return Ok(());
    };
    let mut bytes = Vec::new();
    for held in state.held_in(seg) {
        let need = codec::entry_prefix(&held.writer).saturating_add(held.loc.len as usize);
        if journal.needs_roll(need) {
            flush(journal)?;
            journal.roll(state)?;
        }
        bytes.clear();
        bytes.resize(held.loc.len as usize, 0);
        Journal::read_entry(&*file, held.loc, &mut bytes)?;
        let start = state
            .writer(&held.writer)
            .and_then(|w| w.epochs.get(&held.epoch))
            .map_or(held.ordinal, |e| e.meta.start);
        let entry = Record::Entry {
            writer: &held.writer,
            epoch: held.epoch,
            ordinal: held.ordinal,
            start,
            lac: None,
            trim: 0,
            bytes: &bytes,
        };
        if let Some(loc) = journal.stage(&entry) {
            state.hold(&held.writer, held.epoch, held.ordinal, start, None, 0, loc);
        }
    }
    flush(journal)
}

fn flush(journal: &mut Journal) -> io::Result<()> {
    if let Some(group) = journal.take() {
        let written = group
            .file
            .append(&group.bytes)
            .and_then(|()| group.file.sync());
        if written.is_err() {
            // Best effort: a reopen without a reboot then reads no record
            // that was never synced. The journal is broken either way.
            let _cut = group.file.truncate(group.at);
        }
        written?;
    }
    Ok(())
}
