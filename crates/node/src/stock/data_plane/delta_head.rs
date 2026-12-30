//! The shard head a delta landing takes for its term (crates/meta's
//! `stock_delta`): taken one term up before the delta's first write, so no
//! writer publishes at that term and the next takes the one above, and
//! given back once the landing returns, whatever it came to.

use std::sync::{Arc, Mutex, PoisonError};

use oss_cluster::ClusterError;
use oss_cluster::heads::{Acquisition, ShardHeadStore};
use oss_meta::{DeltaTerm, RestoreError};

/// Takes and gives back a shard's head for a delta.
pub(crate) trait DeltaHeads: Send + Sync {
    /// Takes the head of `shard` of `index` (`uuid`): its new term.
    ///
    /// # Errors
    ///
    /// [`RestoreError::NoDelta`] when it cannot be taken for a delta, the
    /// store's error when it failed.
    fn take(&self, index: &str, uuid: &str, shard: u32) -> Result<i64, RestoreError>;

    /// Gives back the head taken at `term`; a head that moved is left.
    fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64);
}

/// The member's shard heads, taken under its node name and ephemeral id.
pub(crate) struct MemberHeads {
    pub(crate) heads: Arc<ShardHeadStore>,
    pub(crate) node: String,
    pub(crate) ephemeral: String,
}

impl DeltaHeads for MemberHeads {
    fn take(&self, index: &str, uuid: &str, shard: u32) -> Result<i64, RestoreError> {
        let no = |why| RestoreError::NoDelta { shard, why };
        // Unnamed: declined where the take would name a writer whose log a
        // successor replays, since a delta replaces what that log built on.
        match self.heads.acquire_unnamed(
            index,
            shard,
            (&self.node, &self.ephemeral),
            Some(uuid),
            false,
        ) {
            Ok(Some(Acquisition::Won { head, .. })) => Ok(head.term),
            Ok(Some(Acquisition::HeldByAnother(_))) => {
                Err(no("another node holds the shard's head"))
            }
            Ok(None) => Err(no(
                "the shard's head names a writer or an owner not known gone",
            )),
            Err(ClusterError::Blob(b)) => Err(RestoreError::Blob(b)),
            Err(_) => Err(no("the shard's head is unreadable")),
        }
    }

    fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64) {
        if let Err(e) = self
            .heads
            .release(index, shard, &self.node, &self.ephemeral, term, uuid)
        {
            oss_obs::warn!(
                "stock delta head not given back",
                index = index,
                shard = shard,
                why = e.to_string().as_str()
            );
        }
    }
}

/// One landing's head: taken at most once, when the landing asks.
pub(crate) struct Taken<'a> {
    heads: &'a dyn DeltaHeads,
    index: &'a str,
    uuid: &'a str,
    term: Mutex<Option<(u32, i64)>>,
}

impl<'a> Taken<'a> {
    pub(crate) fn new(heads: &'a dyn DeltaHeads, index: &'a str, uuid: &'a str) -> Self {
        Self {
            heads,
            index,
            uuid,
            term: Mutex::new(None),
        }
    }

    /// Gives back the head if the landing took it.
    pub(crate) fn give_back(&self) {
        let taken = self
            .term
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((shard, term)) = taken {
            self.heads.give_back(self.index, self.uuid, shard, term);
        }
    }
}

impl DeltaTerm for Taken<'_> {
    fn take(&self, shard: u32) -> Result<u64, RestoreError> {
        let mut taken = self.term.lock().unwrap_or_else(PoisonError::into_inner);
        let term = match *taken {
            Some((_, term)) => term,
            None => {
                let term = self.heads.take(self.index, self.uuid, shard)?;
                *taken = Some((shard, term));
                term
            }
        };
        Ok(u64::try_from(term).unwrap_or(0))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use oss_meta::{DeltaTerm, RestoreError};

    use super::{DeltaHeads, Taken};

    /// Heads in memory: each take one term up, every call recorded.
    #[derive(Default)]
    pub(crate) struct Heads {
        pub(crate) term: Mutex<i64>,
        pub(crate) refuse: bool,
        pub(crate) calls: Mutex<Vec<String>>,
    }

    impl DeltaHeads for Heads {
        fn take(&self, index: &str, uuid: &str, shard: u32) -> Result<i64, RestoreError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("take {index} {uuid} {shard}"));
            if self.refuse {
                return Err(RestoreError::NoDelta {
                    shard,
                    why: "refused",
                });
            }
            let mut term = self.term.lock().unwrap();
            *term = term.saturating_add(1);
            Ok(*term)
        }

        fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("give back {index} {uuid} {shard} {term}"));
        }
    }

    #[test]
    fn a_landing_takes_the_head_once_and_gives_back_only_what_it_took() {
        let heads = Heads {
            term: Mutex::new(3),
            ..Heads::default()
        };
        let taken = Taken::new(&heads, "logs", "U");
        taken.give_back();
        assert!(heads.calls.lock().unwrap().is_empty(), "nothing taken");
        assert_eq!(taken.take(1).unwrap(), 4);
        assert_eq!(taken.take(1).unwrap(), 4, "taken once a landing");
        taken.give_back();
        taken.give_back();
        assert_eq!(
            *heads.calls.lock().unwrap(),
            ["take logs U 1", "give back logs U 1 4"]
        );

        let refusing = Heads {
            refuse: true,
            ..Heads::default()
        };
        let taken = Taken::new(&refusing, "logs", "U");
        assert!(matches!(taken.take(0), Err(RestoreError::NoDelta { .. })));
        taken.give_back();
        assert_eq!(*refusing.calls.lock().unwrap(), ["take logs U 0"]);
    }

    struct FixedClock;

    impl oss_cluster::LeaseClock for FixedClock {
        fn now_millis(&self) -> i64 {
            1_000
        }

        fn pause(&self, _: std::time::Duration) {}
    }

    /// The member's heads over an emulated bucket, as node `node`.
    fn member(store: &std::sync::Arc<oss_blob::Emulator>, node: &str) -> super::MemberHeads {
        use std::sync::Arc;

        use oss_blob::BlobStore;
        use oss_cluster::heads::ShardHeadStore;
        use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership};
        let blob: Arc<dyn BlobStore> = store.clone();
        let clock: Arc<dyn LeaseClock> = Arc::new(FixedClock);
        let config = LeaseConfig {
            ttl_millis: 60_000,
            max_members: 4,
            conditional_deletes: false,
        };
        let members = Membership::new(Arc::clone(&blob), "c/", Arc::clone(&clock), config).unwrap();
        let oracle = Arc::new(LivenessOracle::new(Arc::new(members)));
        super::MemberHeads {
            heads: Arc::new(ShardHeadStore::new(blob, "c/", clock, 60_000, oracle).unwrap()),
            node: node.to_owned(),
            ephemeral: format!("{node}-eph"),
        }
    }

    #[test]
    fn a_member_takes_a_free_head_one_term_up_and_gives_it_back() {
        let store = std::sync::Arc::new(oss_blob::Emulator::new(1 << 20, 3));
        let one = member(&store, "member-1");
        let first = one.take("logs", "U", 0).unwrap();
        one.give_back("logs", "U", 0, first);
        let second = one.take("logs", "U", 0).unwrap();
        assert!(second > first, "{first} then {second}");
        // A term the head no longer holds is left, with a warning.
        one.give_back("logs", "U", 0, first);
        one.give_back("logs", "U", 0, second);
        // Another member finds the head given back and takes it above.
        let two = member(&store, "member-2");
        let third = two.take("logs", "U", 0).unwrap();
        assert!(third > second, "{second} then {third}");
        // Held by member-2, the head is no delta's for member-1.
        match one.take("logs", "U", 0) {
            Err(RestoreError::NoDelta { shard: 0, why }) => assert!(why.contains("head"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
}
