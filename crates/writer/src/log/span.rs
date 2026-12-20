//! The bytes an epoch of this node's log still holds for its trim point
//! (docs/specs/ebs-accept, EA-vi design L): the entries at or above the
//! lowest unpublished run of any shard in it. Each landed entry's size is
//! added up, with a mark at most every [`MARK_BYTES`], so the bytes above
//! a trim point are known within one mark and the marks below it are
//! dropped. With nothing rolling the epoch, marks grow one per
//! [`MARK_BYTES`] held, bounded by the replica journal's own bound. No
//! request.

/// The bytes between marks: the held bytes are over-counted by at most
/// this much.
pub(crate) const MARK_BYTES: u64 = 4 << 20;

/// The landed bytes of one epoch.
#[derive(Debug, Default)]
pub(crate) struct Span {
    /// Bytes of every entry that landed, or may have.
    total: u64,
    /// `(ordinal, bytes before it)` at most every [`MARK_BYTES`], oldest
    /// first; the first is at or below the last trim seen.
    marks: Vec<(u64, u64)>,
}

impl Span {
    /// The entry at `ordinal`, `len` bytes, landed (or may have); `trim` is
    /// the epoch's trim point now, below which marks are dropped.
    pub(crate) fn note(&mut self, ordinal: u64, len: u64, trim: u64) {
        let due = self
            .marks
            .last()
            .is_none_or(|(_, at)| self.total.saturating_sub(*at) >= MARK_BYTES);
        if due {
            self.drop_below(trim);
            // ALLOC: one mark every MARK_BYTES the epoch holds.
            self.marks.push((ordinal, self.total));
        }
        self.total = self.total.saturating_add(len);
    }

    /// The bytes at or above `trim`, over-counted by at most
    /// [`MARK_BYTES`]; every byte when no mark is at or below it, none
    /// once `trim` reached `next`, the slot after the last entry.
    pub(crate) fn held(&self, trim: u64, next: u64) -> u64 {
        if trim >= next {
            return 0;
        }
        let before = self
            .marks
            .iter()
            .rev()
            .find(|(ordinal, _)| *ordinal <= trim)
            .map_or(0, |(_, at)| *at);
        self.total.saturating_sub(before)
    }

    /// Drops the marks below the last one at or below `trim`.
    fn drop_below(&mut self, trim: u64) {
        let keep = self.marks.iter().rposition(|(ordinal, _)| *ordinal <= trim);
        if let Some(keep) = keep {
            self.marks.drain(..keep);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_above_the_trim_are_counted_within_one_mark() {
        let mut span = Span::default();
        assert_eq!(span.held(0, 0), 0);
        let mb = 1 << 20;
        for ordinal in 0..20 {
            span.note(ordinal, mb, 0);
        }
        assert_eq!(span.held(0, 20), 20 * mb, "nothing published");
        let held = span.held(10, 20);
        assert!((10 * mb..=10 * mb + MARK_BYTES).contains(&held), "{held}");
        assert_eq!(span.held(20, 20), 0, "all published");
        assert_eq!(
            span.held(19, 20),
            20 * mb - span.marks.last().map_or(0, |m| m.1)
        );
    }

    #[test]
    fn marks_below_the_trim_are_dropped_and_stay_bounded() {
        let mut span = Span::default();
        let mb = 1 << 20;
        for ordinal in 0..10_000 {
            span.note(ordinal, mb, ordinal.saturating_sub(8));
        }
        assert!(span.marks.len() <= 4, "{}", span.marks.len());
        assert!(span.held(9_992, 10_000) <= 8 * mb + MARK_BYTES);
        assert!(span.held(9_992, 10_000) >= 8 * mb);
    }
}
