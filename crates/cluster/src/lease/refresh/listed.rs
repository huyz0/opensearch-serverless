//! A refresh's listing of the leases with their values. Where the store
//! serves a listing with values in one call (the state group, not an
//! object store), a refresh that has read two leases one by one takes the
//! rest from the listing instead, a page at a time: a page is asked for
//! only when a lease the refresh needs lies past the last page, so the
//! listing never makes more calls than the reads it saves, and a page
//! holds hundreds of leases, so a refresh after an outage, a restart or a
//! digest writer's turn costs a few calls, not one a member. A lease the
//! listing did not reach (the member cap) or whose value is too long to be
//! a lease is read as before; one the listing went past and did not show
//! is gone, as a read would have found it. The listing is as current as a
//! read made when its page was taken, and is dropped when the refresh ends.

use std::collections::HashMap;

use oss_format::{LEASE_PREFIX, MAX_LEASE_BYTES, MEMBERS_PREFIX, NodeLease};

use super::View;
use crate::error::ClusterError;
use crate::lease::LeaseRead;
use crate::lease::membership::Membership;

/// The key and value bytes a page of the listing asks for.
const PAGE_BYTES: usize = 256 << 10;

/// Reads one by one a refresh makes before it lists the rest.
const READS_BEFORE_LISTING: usize = 2;

/// Where this refresh's listing stands.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Not taken yet.
    #[default]
    NotYet,
    /// Taken up to `last`, with more pages to ask for.
    Open,
    /// Taken to the end of the leases.
    Complete,
    /// Taken up to `last` and stopped at the member cap: keys after it are
    /// read one by one.
    Capped,
    /// The listing failed this refresh: every lease is read.
    Failed,
    /// The store does not serve one, for the life of the node.
    Unserved,
}

/// One refresh's listing, kept in the [`View`] between refreshes only to
/// remember a store that does not serve one.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    state: State,
    reads: usize,
    /// Each listed lease: its generation and value, or `None` for a value
    /// too long to be a lease (read one by one, and refused there).
    leases: HashMap<String, Option<(u64, Vec<u8>)>>,
    /// The last key the listing reached.
    last: Option<String>,
}

/// What the listing says of one key.
enum Lookup {
    Held(u64, Vec<u8>),
    Gone,
    Unknown,
}

impl Listed {
    /// Starts a refresh: no listing, no reads.
    pub(in crate::lease) fn start(&mut self) {
        if self.state != State::Unserved {
            self.state = State::NotYet;
        }
        self.reads = 0;
        self.leases.clear();
        self.last = None;
    }

    fn lookup(&self, key: &str) -> Lookup {
        let reached = match self.state {
            State::Complete => true,
            State::Open | State::Capped => self.last.as_deref().is_some_and(|last| key <= last),
            State::NotYet | State::Failed | State::Unserved => false,
        };
        match self.leases.get(key) {
            // ALLOC: one lease, bounded by MAX_LEASE_BYTES.
            Some(Some((generation, value))) => Lookup::Held(*generation, value.clone()),
            Some(None) => Lookup::Unknown,
            None if reached => Lookup::Gone,
            None => Lookup::Unknown,
        }
    }
}

impl Membership {
    /// The lease at `key` for a refresh: from the refresh's listing when it
    /// holds it, else one read for `why`.
    pub(in crate::lease) fn read_listed(
        &self,
        view: &mut View,
        key: &str,
        why: LeaseRead,
    ) -> Result<Option<(u64, NodeLease)>, ClusterError> {
        loop {
            match view.listed.lookup(key) {
                Lookup::Held(generation, value) => {
                    return Ok(Some((generation, NodeLease::parse(&value)?)));
                }
                Lookup::Gone => return Ok(None),
                Lookup::Unknown => {}
            }
            let listed = &mut view.listed;
            let next_page = match listed.state {
                State::NotYet => listed.reads >= READS_BEFORE_LISTING,
                // Unknown here means the key lies past the last page.
                State::Open => true,
                State::Complete | State::Capped | State::Failed | State::Unserved => false,
            };
            if !next_page {
                listed.reads = listed.reads.saturating_add(1);
                return self.read_lease(key, &mut view.lease, why);
            }
            self.next_page(listed);
        }
    }

    /// Takes the next page of the leases with their values.
    fn next_page(&self, listed: &mut Listed) {
        // ALLOC: the prefix, once a page.
        let prefix = [self.base.as_str(), MEMBERS_PREFIX, LEASE_PREFIX].concat();
        let after = listed.last.take();
        let leases = &mut listed.leases;
        let mut last = None;
        // LIST: one page of the members registers with their values,
        // served only by a store that answers it in one call.
        let page = self
            .store
            .list_values(&prefix, after.as_deref(), PAGE_BYTES, &mut |k, g, v| {
                // ALLOC: one lease a listed member, bounded by
                // MAX_LEASE_BYTES, at most max_members and a page.
                let held = (v.len() <= MAX_LEASE_BYTES).then(|| (g, v.to_vec()));
                // ALLOC: its key, as above.
                leases.insert(k.to_owned(), held);
                // ALLOC: the last key, one a page.
                last = Some(k.to_owned());
            });
        let advanced = last.is_some();
        listed.last = last.or(after);
        if matches!(page, Ok(Some(_))) {
            self.reads.note(LeaseRead::Listing);
        }
        listed.state = match page {
            Ok(None) => State::Unserved,
            Ok(Some(page)) if !page.truncated => State::Complete,
            // A cut page that moved nothing would be asked for again for
            // ever: taken as a failure.
            Err(_) => State::Failed,
            Ok(Some(_)) if !advanced => State::Failed,
            Ok(Some(_)) if listed.leases.len() >= self.config.max_members => State::Capped,
            Ok(Some(_)) => State::Open,
        };
        if matches!(listed.state, State::Failed | State::Unserved) {
            listed.leases.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Listed, Lookup, State};

    fn listed(state: State) -> Listed {
        let mut listed = Listed {
            state,
            last: Some("k5".to_owned()),
            ..Listed::default()
        };
        listed
            .leases
            .insert("k2".to_owned(), Some((7, b"v".to_vec())));
        listed.leases.insert("k3".to_owned(), None);
        listed
    }

    fn of(listed: &Listed, key: &str) -> &'static str {
        match listed.lookup(key) {
            Lookup::Held(7, _) => "held",
            Lookup::Held(..) => "held wrong",
            Lookup::Gone => "gone",
            Lookup::Unknown => "unknown",
        }
    }

    #[test]
    fn a_key_the_listing_passed_is_gone_one_it_did_not_reach_is_unknown() {
        for state in [State::Open, State::Capped] {
            let l = listed(state);
            assert_eq!(
                [
                    of(&l, "k2"),
                    of(&l, "k3"),
                    of(&l, "k4"),
                    of(&l, "k5"),
                    of(&l, "k6")
                ],
                ["held", "unknown", "gone", "gone", "unknown"],
                "{state:?}"
            );
        }
        let l = listed(State::Complete);
        assert_eq!([of(&l, "k4"), of(&l, "k6")], ["gone", "gone"]);
        for state in [State::NotYet, State::Failed, State::Unserved] {
            assert_eq!(of(&listed(state), "k4"), "unknown", "{state:?}");
        }
    }
}
