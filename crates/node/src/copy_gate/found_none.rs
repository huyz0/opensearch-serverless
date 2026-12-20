//! Whether a round found no holder with a copy (docs/specs/ebs-health D1):
//! every holder asked answered that no source it was named had the files,
//! and none confirmed. A busy, refused (expired, failed, timed out) or
//! stale answer means a copy may still exist, so the round says nothing.

use super::ShardGate;
use super::holder::Answer;

/// The answers of one round, as they bear on whether a copy exists.
#[derive(Debug, Default)]
pub(super) struct Tally {
    /// Holders that answered no source had the files.
    no_source: u32,
    /// Any other answer than a confirmation or no source.
    other: bool,
}

impl Tally {
    /// Counts `answer`.
    pub(super) fn note(&mut self, answer: &Answer) {
        match answer {
            Answer::NoSource => self.no_source = self.no_source.saturating_add(1),
            Answer::Confirmed(_) => {}
            Answer::Stale | Answer::Refused | Answer::Busy => self.other = true,
        }
    }

    /// Whether the round found no copy: some holder asked, every one said
    /// no source had the files, and `none_confirmed`.
    pub(super) fn found_none(&self, none_confirmed: bool) -> bool {
        none_confirmed && self.no_source > 0 && !self.other
    }
}

impl ShardGate {
    /// Whether this gate's last round ended short with every holder asked
    /// answering that no source it was named had the files.
    #[must_use]
    pub fn found_none(&self) -> bool {
        self.state().found_none
    }
}

#[cfg(test)]
mod tests {
    use super::{Answer, Tally};

    #[test]
    fn only_a_round_of_no_source_answers_finds_none() {
        let tally = |answers: &[Answer], none_confirmed| {
            let mut t = Tally::default();
            for a in answers {
                t.note(a);
            }
            t.found_none(none_confirmed)
        };
        assert!(tally(&[Answer::NoSource, Answer::NoSource], true));
        assert!(!tally(&[], true), "nobody asked");
        assert!(!tally(&[Answer::NoSource], false), "one confirmed");
        assert!(!tally(&[Answer::NoSource, Answer::Busy], true), "busy");
        assert!(
            !tally(&[Answer::NoSource, Answer::Refused], true),
            "refused"
        );
        assert!(!tally(&[Answer::NoSource, Answer::Stale], true), "stale");
        assert!(tally(
            &[Answer::Confirmed("e".into()), Answer::NoSource],
            true
        ));
    }
}
