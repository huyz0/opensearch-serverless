//! The gate between a provider's "something changed" and the refresh.
//!
//! Pure: the caller passes the time, in milliseconds on any clock that only
//! moves forward, and runs what it is told. A change wants one refresh;
//! refreshes run at most once a gap and changes inside a gap coalesce into
//! the one that waits. A candidate that names a node whose lease is not
//! there yet is asked for again after 1, 2 and 4 s, then left alone for a
//! minute.

use std::time::Duration;

use oss_format::lease_key;

use super::Candidates;

/// When a candidate whose lease was not found is read again, after each miss.
const RETRIES: [u64; 3] = [1_000, 2_000, 4_000];

/// How long a candidate that kept missing is not read.
const HOLD_OUT_MILLIS: u64 = 60_000;

/// A candidate waiting to be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// The node id to read the lease of.
    pub node_id: String,
    attempts: usize,
    due_at: u64,
}

/// What a provider's changes have asked of the node, and what it has done.
#[derive(Debug)]
pub struct Trigger {
    gap: u64,
    max_entries: usize,
    last_run: Option<u64>,
    wanted: bool,
    pending: Vec<Pending>,
    held_out: Vec<(String, u64)>,
}

impl Trigger {
    /// A trigger running at most once a `gap`, keeping at most `max_entries`
    /// candidates pending and as many held out.
    pub fn new(gap: Duration, max_entries: usize) -> Self {
        Self {
            gap: u64::try_from(gap.as_millis()).unwrap_or(u64::MAX),
            max_entries,
            last_run: None,
            wanted: false,
            // ALLOC: at most max_entries.
            pending: Vec::new(),
            // ALLOC: at most max_entries.
            held_out: Vec::new(),
        }
    }

    /// A provider listed `candidates`, which differ from what it last said.
    pub fn changed(&mut self, now: u64, candidates: &Candidates) {
        self.wanted = true;
        self.held_out.retain(|(_, until)| *until > now);
        for candidate in candidates.items.iter().take(self.max_entries) {
            let Some(id) = candidate.node_id.as_deref() else {
                continue;
            };
            if lease_key("", id).is_err()
                || self.pending.len() >= self.max_entries
                || self.pending.iter().any(|p| p.node_id == id)
                || self.held_out.iter().any(|(held, _)| held == id)
            {
                continue;
            }
            self.pending.push(Pending {
                // ALLOC: one id a candidate, at most max_entries.
                node_id: id.to_owned(),
                attempts: 0,
                due_at: now,
            });
        }
    }

    /// A refresh ran at `at` without this trigger: the gap counts from it.
    pub fn note_run(&mut self, at: u64) {
        self.last_run = Some(self.last_run.map_or(at, |last| last.max(at)));
    }

    /// The node ids to read the leases of if a refresh is to run now, or
    /// `None` when none is wanted or the gap has not passed. An empty list
    /// is a refresh that names no one.
    pub fn due(&mut self, now: u64) -> Option<Vec<String>> {
        let open = self
            .last_run
            .is_none_or(|last| now.saturating_sub(last) >= self.gap);
        let ready = |p: &&Pending| p.due_at <= now;
        if !open || !(self.wanted || self.pending.iter().any(|p| ready(&p))) {
            return None;
        }
        self.last_run = Some(now);
        self.wanted = false;
        let due = self.pending.iter().filter(ready);
        // ALLOC: the ids due, at most max_entries.
        Some(due.map(|p| p.node_id.clone()).collect())
    }

    /// The refresh `due` started ended: `found` says whether a node id is
    /// live in the view it read, `None` when the refresh failed.
    pub fn refreshed(&mut self, now: u64, named: &[String], found: Option<&dyn Fn(&str) -> bool>) {
        for id in named {
            let Some(at) = self.pending.iter().position(|p| &p.node_id == id) else {
                continue;
            };
            if found.is_some_and(|found| found(id)) {
                self.pending.swap_remove(at);
                continue;
            }
            let entry = &mut self.pending[at];
            let missed = entry.attempts;
            entry.attempts = missed.saturating_add(1);
            if let Some(wait) = RETRIES.get(missed) {
                entry.due_at = now.saturating_add(*wait);
                continue;
            }
            let gone = self.pending.swap_remove(at);
            if self.held_out.len() >= self.max_entries && !self.held_out.is_empty() {
                self.held_out.remove(0);
            }
            self.held_out
                .push((gone.node_id, now.saturating_add(HOLD_OUT_MILLIS)));
        }
        self.held_out.retain(|(_, until)| *until > now);
    }

    /// The time at which `due` next can answer, or `None` when nothing waits.
    pub fn next_wake(&self, now: u64) -> Option<u64> {
        let open_at = self
            .last_run
            .map_or(0, |last| last.saturating_add(self.gap));
        let waiting = self.pending.iter().map(|p| p.due_at);
        let wanted = self.wanted.then_some(0);
        waiting
            .chain(wanted)
            .map(|at| at.max(open_at).max(now))
            .min()
    }

    /// How many candidates wait and how many are held out.
    pub fn sizes(&self) -> (usize, usize) {
        (self.pending.len(), self.held_out.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Candidate, Token};

    fn listing(ids: &[&str]) -> Candidates {
        Candidates {
            token: Token(1),
            items: ids
                .iter()
                .map(|id| Candidate {
                    node_id: Some((*id).to_owned()),
                    address: "10.0.0.9:9300".to_owned(),
                })
                .collect(),
        }
    }

    fn trigger() -> Trigger {
        Trigger::new(Duration::from_secs(1), 512)
    }

    fn never(_: &str) -> bool {
        false
    }

    #[test]
    fn a_refresh_run_elsewhere_holds_the_gap_and_never_moves_it_back() {
        let mut t = trigger();
        t.changed(0, &listing(&["b"]));
        t.note_run(5_000);
        assert_eq!(t.due(5_500), None, "inside the gap");
        t.note_run(1_000);
        assert_eq!(t.due(5_900), None, "an older read changes nothing");
        assert_eq!(t.due(6_000), Some(vec!["b".to_owned()]));
    }

    #[test]
    fn nothing_wanted_means_nothing_runs() {
        let mut t = trigger();
        assert_eq!(t.due(0), None);
        assert_eq!(t.next_wake(0), None);
    }

    #[test]
    fn a_change_runs_one_refresh_at_once_naming_the_candidate() {
        let mut t = trigger();
        t.changed(5_000, &listing(&["b"]));
        assert_eq!(t.due(5_000), Some(vec!["b".to_owned()]));
        assert_eq!(t.due(5_000), None, "wanted once, run once");
    }

    #[test]
    fn a_change_with_no_id_runs_a_refresh_naming_no_one() {
        let mut t = trigger();
        let mut c = listing(&[]);
        c.items.push(Candidate {
            node_id: None,
            address: "10.0.0.2:9300".to_owned(),
        });
        t.changed(0, &c);
        assert_eq!(t.due(0), Some(Vec::new()));
    }

    #[test]
    fn changes_inside_the_gap_coalesce_into_one_refresh_when_it_ends() {
        let mut t = trigger();
        t.changed(0, &listing(&["a"]));
        assert!(t.due(0).is_some());
        t.refreshed(0, &["a".to_owned()], Some(&|_: &str| true));
        for i in 1..50_u64 {
            t.changed(i * 10, &listing(&["c"]));
            assert_eq!(t.due(i * 10), None, "inside the gap");
        }
        assert_eq!(t.next_wake(500), Some(1_000));
        assert_eq!(t.due(999), None);
        assert_eq!(t.due(1_000), Some(vec!["c".to_owned()]));
        assert_eq!(t.due(1_000), None);
    }

    #[test]
    fn ten_thousand_changes_allow_at_most_a_refresh_a_second_plus_one() {
        let mut t = trigger();
        let mut runs = 0_u32;
        for i in 0..10_000_u64 {
            let now = i; // one change a millisecond for ten seconds
            t.changed(now, &listing(&["x"]));
            if let Some(named) = t.due(now) {
                runs += 1;
                t.refreshed(now, &named, Some(&|_: &str| true));
            }
        }
        assert!(runs <= 11, "{runs} refreshes in ten seconds");
        assert!(runs >= 10, "{runs}: the gate should not starve it");
    }

    #[test]
    fn a_missing_lease_is_read_again_after_one_two_and_four_seconds_then_held_out() {
        let mut t = trigger();
        t.changed(0, &listing(&["b"]));
        let mut at = Vec::new();
        let mut now = 0;
        while let Some(named) = t.due(now) {
            at.push(now);
            t.refreshed(now, &named, Some(&never));
            match t.next_wake(now) {
                Some(next) => now = next,
                None => break,
            }
        }
        assert_eq!(at, vec![0, 1_000, 3_000, 7_000]);
        assert_eq!(t.sizes(), (0, 1));
    }

    #[test]
    fn a_held_out_candidate_listed_again_starts_nothing_until_the_minute_ends() {
        let mut t = trigger();
        t.changed(0, &listing(&["b"]));
        for now in [0, 1_000, 3_000, 7_000] {
            let named = t.due(now).expect("due");
            t.refreshed(now, &named, Some(&never));
        }
        t.changed(10_000, &listing(&["b"]));
        // The change still wants a refresh, but it names no one.
        assert_eq!(t.due(10_000), Some(Vec::new()));
        t.changed(66_000, &listing(&["b"]));
        assert_eq!(t.due(66_000), Some(Vec::new()));
        t.changed(67_000, &listing(&["b"]));
        assert_eq!(t.due(67_000), Some(vec!["b".to_owned()]));
    }

    #[test]
    fn a_found_candidate_is_forgotten() {
        let mut t = trigger();
        t.changed(0, &listing(&["b"]));
        let named = t.due(0).expect("due");
        t.refreshed(0, &named, Some(&|id: &str| id == "b"));
        assert_eq!(t.sizes(), (0, 0));
        assert_eq!(t.next_wake(0), None);
    }

    #[test]
    fn a_failed_refresh_counts_as_a_miss() {
        let mut t = trigger();
        t.changed(0, &listing(&["b"]));
        let named = t.due(0).expect("due");
        t.refreshed(0, &named, None);
        assert_eq!(t.next_wake(0), Some(1_000));
    }

    #[test]
    fn an_invalid_node_id_is_dropped() {
        let mut t = trigger();
        t.changed(0, &listing(&["", "a/b", "ok"]));
        assert_eq!(t.due(0), Some(vec!["ok".to_owned()]));
    }

    #[test]
    fn a_candidate_already_waiting_is_not_restarted() {
        let mut t = trigger();
        t.changed(0, &listing(&["b"]));
        let named = t.due(0).expect("due");
        t.refreshed(0, &named, Some(&never));
        t.changed(500, &listing(&["b"]));
        // Still due at 1 s as before, not pushed back by the new listing.
        assert_eq!(t.due(1_000), Some(vec!["b".to_owned()]));
    }

    #[test]
    fn more_candidates_than_the_bound_keep_the_first_ones() {
        let mut t = Trigger::new(Duration::from_secs(1), 3);
        t.changed(0, &listing(&["a", "b", "c", "d", "e"]));
        assert_eq!(
            t.due(0),
            Some(vec!["a".to_owned(), "b".to_owned(), "c".to_owned()])
        );
        t.refreshed(
            0,
            &["a".to_owned(), "b".to_owned(), "c".to_owned()],
            Some(&never),
        );
        assert!(t.sizes().0 <= 3);
    }

    #[test]
    fn held_out_never_exceeds_the_bound() {
        let mut t = Trigger::new(Duration::from_secs(1), 2);
        let mut now = 0;
        for round in 0..10 {
            let id = format!("n{round}");
            t.changed(now, &listing(&[&id]));
            // Run it through all four misses.
            for _ in 0..4 {
                if let Some(named) = t.due(now) {
                    t.refreshed(now, &named, Some(&never));
                }
                now += 4_000;
            }
            assert!(t.sizes().1 <= 2, "round {round}: {:?}", t.sizes());
        }
    }
}
