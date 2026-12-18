//! The change feed a [`super::StateStore`] may offer: what changed under a
//! prefix after a token, answered at once or held until something does
//! (a long poll), so a cache learns of a change without reading what it
//! caches again and again.
//!
//! A backend with no feed (an object store) answers `None` and its callers
//! poll as before. [`FeedLog`] is the bounded record an in-process backend
//! keeps to answer from.

use std::collections::VecDeque;

/// One change a feed reports: a register created or swapped to
/// `generation`, or deleted (`None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    /// The register's key.
    pub key: String,
    /// Its generation after the change; `None` for a delete.
    pub generation: Option<u64>,
}

/// A feed's answer to [`super::StateStore::watch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Watched {
    /// Changes after the token asked with, in order, each at least once.
    Changes {
        /// The changes under the prefix.
        events: Vec<WatchEvent>,
        /// The token to ask with next. When `more` is false it is at least
        /// the backend's committed state when the call arrived: every
        /// change under the prefix up to it is in `events` or was in an
        /// earlier answer.
        token: u64,
        /// The page was cut at `max`: more follow, and `token` is just
        /// before the next of them, so it covers no committed state.
        more: bool,
    },
    /// The backend cannot list every change after the token: it was
    /// dropped (behind the feed's floor) or the prefix is no longer wholly
    /// served here. The caller starts again from the head.
    TooOld,
}

/// The most changes one answer holds.
pub const MAX_WATCH_EVENTS: usize = 10_000;

/// A bounded run of the latest changes, numbered from 1.
#[derive(Debug)]
pub(crate) struct FeedLog {
    events: VecDeque<(u64, String, Option<u64>)>,
    head: u64,
    // Changes at or below this number may be missing.
    floor: u64,
    cap: usize,
}

impl FeedLog {
    /// A feed keeping the latest `cap` changes (at least one).
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            // ALLOC: none until a change; then at most `cap` entries.
            events: VecDeque::new(),
            head: 0,
            floor: 0,
            cap: cap.max(1),
        }
    }

    /// Records a change to `key`.
    pub(crate) fn note(&mut self, key: &str, generation: Option<u64>) {
        self.head = self.head.saturating_add(1);
        // ALLOC: one key a change, at most `cap` kept.
        self.events
            .push_back((self.head, key.to_owned(), generation));
        while self.events.len() > self.cap {
            if let Some((n, _, _)) = self.events.pop_front() {
                self.floor = n;
            }
        }
    }

    /// The answer to a watch after `after` (`None`: the head, no events).
    pub(crate) fn since(&self, prefix: &str, after: Option<u64>, max: usize) -> Watched {
        let Some(after) = after else {
            return Watched::Changes {
                // ALLOC: none: an empty list.
                events: Vec::new(),
                token: self.head,
                more: false,
            };
        };
        if after < self.floor || after > self.head {
            return Watched::TooOld;
        }
        let max = max.clamp(1, MAX_WATCH_EVENTS);
        let start = self.events.partition_point(|(n, _, _)| *n <= after);
        // ALLOC: at most `max` events, each one kept key.
        let mut events = Vec::new();
        for (n, key, generation) in self.events.iter().skip(start) {
            if !key.starts_with(prefix) {
                continue;
            }
            if events.len() >= max {
                let token = n.saturating_sub(1).max(after);
                return Watched::Changes {
                    events,
                    token,
                    more: true,
                };
            }
            // ALLOC: one event a change answered, at most `max`.
            events.push(WatchEvent {
                key: key.clone(),
                generation: *generation,
            });
        }
        Watched::Changes {
            events,
            token: self.head,
            more: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(w: &Watched) -> Vec<&str> {
        match w {
            Watched::Changes { events, .. } => events.iter().map(|e| e.key.as_str()).collect(),
            Watched::TooOld => Vec::new(),
        }
    }

    #[test]
    fn a_feed_lists_changes_after_a_token_under_a_prefix_and_cuts_pages() {
        let mut feed = FeedLog::new(8);
        assert_eq!(
            feed.since("a/", None, 10),
            Watched::Changes {
                events: Vec::new(),
                token: 0,
                more: false
            }
        );
        feed.note("a/1", Some(5));
        feed.note("b/1", Some(6));
        feed.note("a/2", None);
        let all = feed.since("a/", Some(0), 10);
        assert_eq!(keys(&all), ["a/1", "a/2"]);
        assert!(matches!(
            all,
            Watched::Changes {
                token: 3,
                more: false,
                ..
            }
        ));
        let cut = feed.since("a/", Some(0), 1);
        assert_eq!(keys(&cut), ["a/1"]);
        // The page stops before the next matching change, so asking again
        // from its token returns it.
        let Watched::Changes { token, more, .. } = cut else {
            panic!("changes")
        };
        assert!(more);
        assert_eq!(keys(&feed.since("a/", Some(token), 1)), ["a/2"]);
        assert_eq!(
            feed.since("a/", Some(2), 10),
            Watched::Changes {
                events: vec![WatchEvent {
                    key: "a/2".into(),
                    generation: None
                }],
                token: 3,
                more: false
            }
        );
        assert_eq!(feed.since("a/", Some(4), 10), Watched::TooOld, "a future");
    }

    #[test]
    fn a_token_behind_what_the_feed_keeps_is_too_old() {
        let mut feed = FeedLog::new(2);
        for i in 0..4 {
            feed.note("k", Some(i));
        }
        assert_eq!(feed.since("", Some(1), 10), Watched::TooOld);
        assert_eq!(keys(&feed.since("", Some(2), 10)), ["k", "k"]);
    }
}
