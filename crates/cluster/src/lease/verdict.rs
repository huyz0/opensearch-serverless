//! Deciding that a silent node is dead (spec `docs/specs/lease-heartbeat`,
//! AC-3 and AC-4).
//!
//! Pure rules over what watchers and probes reported: no request is made
//! here. A verdict needs two distinct watchers that heard nothing and three
//! indirect probes, through peers that are not the watcher's ring
//! neighbours, that heard nothing either. It is withheld when too many
//! randomly sampled peers are unreachable (the watcher itself may be the one
//! cut off) and when this observer has already spent its share of the
//! cluster-wide cap.

/// Watchers that must have heard nothing, the deciding one included.
pub const MIN_SILENT_WATCHERS: usize = 2;

/// Indirect probes that must all have heard nothing.
pub const PROBES: usize = 3;

/// Peers sampled to tell a dead node from a cut-off observer.
pub const SAMPLE: usize = 20;

/// Of the sample, the share (in percent) that may fail before the observer
/// stands down: past it a verdict waits for the anchor instead.
pub const STAND_DOWN_PERCENT: usize = 30;

/// What one indirect probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// The node answered the prober.
    Answered,
    /// The prober asked the node and heard nothing.
    Silent,
    /// The prober could not be reached, which says nothing of the node.
    Unreachable,
}

/// Whether the evidence says the node is dead.
///
/// `silent_watchers` counts the distinct watchers (this one included) that
/// heard no answer; a watcher that is itself dead is not counted by the
/// caller.
pub fn is_dead(silent_watchers: usize, probes: &[Probe]) -> bool {
    silent_watchers >= MIN_SILENT_WATCHERS
        && probes.iter().filter(|p| **p == Probe::Silent).count() >= PROBES
        && !probes.contains(&Probe::Answered)
}

/// Whether this observer is probably the one cut off: more than
/// [`STAND_DOWN_PERCENT`] of the `sampled` peers did not answer it. An empty
/// sample proves nothing, so it does not stand down.
pub fn stands_down(sampled: usize, failed: usize) -> bool {
    sampled > 0 && failed.saturating_mul(100) > sampled.saturating_mul(STAND_DOWN_PERCENT)
}

/// The most verdicts a minute for a fleet of `members`: one in fifty, and
/// never fewer than two.
pub fn cap_per_minute(members: usize) -> usize {
    members.checked_div(50).unwrap_or(0).max(2)
}

/// Verdicts this observer has taken in the last minute, on a monotonic
/// clock, against [`cap_per_minute`].
#[derive(Debug, Default)]
pub struct Spent {
    at: Vec<u64>,
    /// Slots taken under a name, each counted once a minute however often
    /// it is asked for (a lost zone's verdicts).
    named: Vec<(u64, String)>,
}

/// A minute, in milliseconds.
const MINUTE_MILLIS: u64 = 60_000;

impl Spent {
    /// Takes a verdict slot at `now_millis` if one is free under a cap of
    /// `cap`: true when taken.
    pub fn take(&mut self, now_millis: u64, cap: usize) -> bool {
        if self.spent(now_millis) >= cap {
            return false;
        }
        // ALLOC: at most `cap` timestamps, the verdicts of one minute.
        self.at.push(now_millis);
        true
    }

    /// Takes the slot named `who`: true when it is already held from the
    /// last minute, or when one is free under `cap` and is taken now.
    pub fn take_as(&mut self, now_millis: u64, cap: usize, who: &str) -> bool {
        let held = self.spent(now_millis);
        if self.named.iter().any(|(_, w)| w == who) {
            return true;
        }
        if held >= cap {
            return false;
        }
        // ALLOC: one name, at most `cap` a minute.
        self.named.push((now_millis, who.to_owned()));
        true
    }

    /// Slots held from the last minute, after dropping older ones.
    fn spent(&mut self, now_millis: u64) -> usize {
        let fresh = |t: u64| now_millis.saturating_sub(t) < MINUTE_MILLIS;
        self.at.retain(|t| fresh(*t));
        self.named.retain(|(t, _)| fresh(*t));
        self.at.len().saturating_add(self.named.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SILENT: [Probe; 3] = [Probe::Silent; 3];

    #[test]
    fn a_node_is_dead_only_with_two_silent_watchers_and_three_silent_probes() {
        assert!(is_dead(2, &SILENT));
        assert!(is_dead(3, &SILENT));
        assert!(!is_dead(1, &SILENT), "one watcher is not enough");
        assert!(!is_dead(0, &SILENT));
        assert!(!is_dead(2, &[Probe::Silent, Probe::Silent]), "two probes");
        assert!(!is_dead(2, &[]));
    }

    #[test]
    fn one_probe_that_heard_the_node_is_enough_to_withhold_the_verdict() {
        let answered = [Probe::Silent, Probe::Silent, Probe::Silent, Probe::Answered];
        assert!(!is_dead(2, &answered), "an answer outweighs three silences");
        assert!(!is_dead(2, &[Probe::Answered; 3]));
    }

    #[test]
    fn an_unreachable_prober_counts_for_nothing_either_way() {
        let one_lost = [
            Probe::Silent,
            Probe::Silent,
            Probe::Silent,
            Probe::Unreachable,
        ];
        assert!(is_dead(2, &one_lost), "three silent probes remain");
        let two_lost = [Probe::Silent, Probe::Silent, Probe::Unreachable];
        assert!(!is_dead(2, &two_lost), "only two probes were conclusive");
    }

    #[test]
    fn an_observer_stands_down_past_thirty_percent_of_its_sample_and_not_at_it() {
        assert!(!stands_down(SAMPLE, 0));
        assert!(!stands_down(SAMPLE, 6), "6 of 20 is exactly 30%");
        assert!(stands_down(SAMPLE, 7), "7 of 20 is past it");
        assert!(stands_down(SAMPLE, SAMPLE));
        assert!(!stands_down(0, 0), "an empty sample proves nothing");
        assert!(!stands_down(0, 5));
        assert!(stands_down(10, 4));
        assert!(!stands_down(10, 3));
    }

    #[test]
    fn the_cap_is_one_in_fifty_members_and_never_below_two() {
        assert_eq!(cap_per_minute(0), 2);
        assert_eq!(cap_per_minute(99), 2);
        assert_eq!(cap_per_minute(100), 2);
        assert_eq!(cap_per_minute(149), 2);
        assert_eq!(cap_per_minute(150), 3);
        assert_eq!(cap_per_minute(400), 8);
    }

    #[test]
    fn verdict_slots_run_out_at_the_cap_and_come_back_after_a_minute() {
        let mut spent = Spent::default();
        assert!(spent.take(1_000, 2));
        assert!(spent.take(1_500, 2));
        assert!(!spent.take(2_000, 2), "the cap is spent");
        assert!(
            !spent.take(60_999, 2),
            "the first slot is not yet a minute old"
        );
        assert!(spent.take(61_000, 2), "the first slot is a minute old");
        assert!(!spent.take(61_100, 2));
        assert!(spent.take(120_000, 2), "both older slots are gone");
        let mut none = Spent::default();
        assert!(!none.take(1, 0), "a cap of zero never takes");
        assert!(!none.take_as(1, 0, "zone#a"));
    }

    // docs/specs/zone-loss-takeover AC-2
    #[test]
    fn a_named_slot_counts_once_a_minute_against_the_same_cap() {
        let mut spent = Spent::default();
        assert!(spent.take_as(1_000, 2, "zone#a"));
        assert!(spent.take_as(1_100, 2, "zone#a"), "held: no new slot");
        assert!(spent.take(1_200, 2), "one slot was left");
        assert!(!spent.take_as(1_300, 2, "zone#b"), "the cap is spent");
        assert!(spent.take_as(1_400, 2, "zone#a"), "still held");
        assert!(
            spent.take_as(61_000, 2, "zone#b"),
            "zone#a's minute is over"
        );
        assert!(!spent.take(61_100, 2), "zone#b and the plain slot");
        assert!(spent.take(61_200, 2), "the plain slot's minute is over");
    }
}
