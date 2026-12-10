//! The logs of the nodes a batch of takes replays, each made once.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_format::NodeLogEpoch;

use crate::log::{NodeLogTakeover, TakeoverError};

/// Makes the reader of one node's log: it reads the node's lease, so it is
/// what a batch of takes must not do once a shard. `None` when the node has
/// no lease left, and so no log to read.
pub type PredecessorsFactory =
    Box<dyn Fn(&str) -> Result<Option<Arc<NodeLogTakeover>>, TakeoverError> + Send + Sync>;

/// Reads the epochs a node's lease names now; `None` when it has no lease.
pub type EpochReader =
    Box<dyn Fn(&str) -> Result<Option<Vec<NodeLogEpoch>>, TakeoverError> + Send + Sync>;

/// The predecessors the takes share: one [`NodeLogTakeover`] per node, and
/// with it one fence and one lease read, however many of the shards taken
/// name it; [`Predecessors::current`] checks a log made earlier against the
/// lease again, once a take a writer.
pub struct Predecessors {
    make: PredecessorsFactory,
    epochs_now: Option<EpochReader>,
    made: Mutex<BTreeMap<String, Option<Arc<NodeLogTakeover>>>>,
}

impl Predecessors {
    /// Predecessors made by `make`.
    #[must_use]
    pub fn new(make: PredecessorsFactory) -> Self {
        Self {
            make,
            // ALLOC: one entry a node whose log the batch reads, a handful.
            made: Mutex::new(BTreeMap::new()),
            epochs_now: None,
        }
    }

    /// Predecessors that can check a log made earlier against its node's
    /// lease as it stands, through `read` ([`Predecessors::current`]).
    #[must_use]
    pub fn with_epochs(mut self, read: EpochReader) -> Self {
        self.epochs_now = Some(read);
        self
    }

    /// The log of `writer` as its lease names it at this moment: the one
    /// made before when its lease names the same epochs, else a new one
    /// that fences them. A take calls it once a writer, after it has won
    /// the shard's head, so an epoch the node opened before the win is seen:
    /// a node that died, returned under its id with new epochs and died
    /// again is not read by the epochs it had when it was first taken from.
    /// One register read when a log was made before, none when it is made
    /// now (the factory reads the lease).
    ///
    /// # Errors
    ///
    /// As [`Predecessors::of`], or the lease not reading.
    pub fn current(&self, writer: &str) -> Result<Option<Arc<NodeLogTakeover>>, TakeoverError> {
        let known = {
            let made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
            made.get(writer).cloned()
        };
        let (Some(read), Some(known)) = (&self.epochs_now, known) else {
            return self.of(writer);
        };
        let now = read(writer)?;
        let same = match (&known, &now) {
            (Some(log), Some(epochs)) => same_epochs(log.epochs(), epochs),
            (None, None) => true,
            // A lease that was gone and is back, or one that is gone now
            // of a log made from it: made again from what is there.
            (None, Some(_)) | (Some(_), None) => false,
        };
        if same {
            return Ok(known);
        }
        self.forget(writer);
        self.of(writer)
    }

    /// The log of `writer`, made on the first ask.
    ///
    /// # Errors
    ///
    /// When the factory fails; the next ask tries again.
    pub fn of(&self, writer: &str) -> Result<Option<Arc<NodeLogTakeover>>, TakeoverError> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = made.get(writer) {
            return Ok(known.clone());
        }
        let log = (self.make)(writer)?;
        // ALLOC: the node's name, once a batch.
        made.insert(writer.to_owned(), log.clone());
        Ok(log)
    }

    /// The log of `writer` as its lease names it now: the one made before
    /// when it was made from the same epochs, else a new one, so a node that
    /// died, came back under the same id with new epochs and died again is
    /// not read as it was.
    ///
    /// # Errors
    ///
    /// As [`Predecessors::of`].
    pub fn of_naming(
        &self,
        writer: &str,
        epochs: &[NodeLogEpoch],
    ) -> Result<Option<Arc<NodeLogTakeover>>, TakeoverError> {
        let stale = {
            let made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
            made.get(writer)
                .and_then(Option::as_ref)
                .is_some_and(|log| !same_epochs(log.epochs(), epochs))
        };
        if stale {
            self.forget(writer);
        }
        self.of(writer)
    }

    /// Drops what was made of `writer`'s log: the next ask reads its lease
    /// and fences again. For a log that was collected.
    pub fn forget(&self, writer: &str) {
        self.made
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(writer);
    }
}

/// Whether two lease views name the same epochs; a later trim point or
/// landed hint of the same epoch is the same log.
fn same_epochs(a: &[NodeLogEpoch], b: &[NodeLogEpoch]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.epoch == y.epoch)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use oss_blob::{BlobStore, Emulator};

    use super::*;
    use crate::log::NodeLogStore;

    fn epoch(epoch: i64, trim: i64) -> NodeLogEpoch {
        NodeLogEpoch {
            epoch,
            trim,
            landed: 0,
        }
    }

    /// Predecessors whose factory counts its calls and reads `epochs`.
    fn counting(epochs: Vec<NodeLogEpoch>) -> (Predecessors, Arc<AtomicU64>) {
        let calls = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&calls);
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let p = Predecessors::new(Box::new(move |writer| {
            seen.fetch_add(1, Ordering::SeqCst);
            let log = NodeLogStore::new(Arc::clone(&store), "", writer).expect("log");
            Ok(Some(Arc::new(NodeLogTakeover::new(
                log,
                epochs.clone(),
                "node-2",
                2,
            ))))
        }));
        (p, calls)
    }

    #[test]
    fn a_log_named_by_the_same_epochs_is_the_one_made_before() {
        let (p, calls) = counting(vec![epoch(1, 0)]);
        let first = p.of("node-1").expect("made").expect("a log");
        // A later trim point of the same epoch is the same log.
        let again = p
            .of_naming("node-1", &[epoch(1, 5)])
            .expect("made")
            .expect("a log");
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_log_named_by_other_epochs_is_made_again() {
        let (p, calls) = counting(vec![epoch(1, 0)]);
        let first = p.of("node-1").expect("made").expect("a log");
        let other = p
            .of_naming("node-1", &[epoch(2, 0)])
            .expect("made")
            .expect("a log");
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let more = p
            .of_naming("node-1", &[epoch(2, 0), epoch(3, 0)])
            .expect("made")
            .expect("a log");
        assert!(!Arc::ptr_eq(&other, &more), "a longer list is another log");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn naming_a_node_not_made_yet_makes_it_once() {
        let (p, calls) = counting(vec![epoch(1, 0)]);
        let log = p
            .of_naming("node-1", &[epoch(1, 0)])
            .expect("made")
            .expect("a log, not none");
        assert_eq!(log.predecessor(), "node-1");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn forgetting_a_node_makes_it_again_on_the_next_ask() {
        let (p, calls) = counting(vec![epoch(1, 0)]);
        p.of("node-1").expect("made");
        p.of("node-1").expect("known");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        p.forget("node-1");
        p.of("node-1").expect("made");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_log_is_checked_against_the_lease_and_made_again_when_it_names_new_epochs() {
        use std::sync::Mutex;
        let (p, calls) = counting(vec![epoch(1, 0)]);
        let named = Arc::new(Mutex::new(vec![epoch(1, 0)]));
        let reading = Arc::clone(&named);
        let reads = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&reads);
        let p = p.with_epochs(Box::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(Some(reading.lock().expect("lock").clone()))
        }));
        let first = p.current("node-1").expect("made").expect("a log");
        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "made now: the factory read the lease"
        );
        let again = p.current("node-1").expect("checked").expect("a log");
        assert!(Arc::ptr_eq(&first, &again), "the same epochs: the same log");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The node returned and logged in new epochs.
        *named.lock().expect("lock") = vec![epoch(1, 0), epoch(2, 0)];
        let after = p.current("node-1").expect("made again").expect("a log");
        assert!(!Arc::ptr_eq(&first, &after));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn epoch_lists_are_the_same_when_their_epoch_numbers_are() {
        assert!(same_epochs(&[], &[]));
        assert!(same_epochs(
            &[epoch(1, 0), epoch(2, 3)],
            &[epoch(1, 9), epoch(2, 0)]
        ));
        assert!(!same_epochs(&[epoch(1, 0)], &[epoch(2, 0)]));
        assert!(!same_epochs(
            &[epoch(1, 0), epoch(2, 0)],
            &[epoch(1, 0), epoch(3, 0)]
        ));
        assert!(!same_epochs(&[epoch(1, 0)], &[epoch(1, 0), epoch(2, 0)]));
        assert!(!same_epochs(&[epoch(1, 0), epoch(2, 0)], &[epoch(1, 0)]));
    }
}
