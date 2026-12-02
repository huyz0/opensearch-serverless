//! How a joiner's announce is sent: to every peer from a few threads, each
//! from its own place in the peers, and again to those that did not answer.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Runs `send` on every item from up to `workers` threads, one answer each, in
/// the items' order.
fn send_all<T: Sync>(
    items: &[&T],
    workers: usize,
    send: &(impl Fn(&T) -> Option<bool> + Sync),
) -> Vec<Option<bool>> {
    let answers = Mutex::new(vec![None; items.len()]);
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers.min(items.len()).max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let answer = send(item);
                    if let Some(slot) = answers
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_mut(i)
                    {
                        *slot = answer;
                    }
                }
            });
        }
    });
    answers.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Sends to each peer, then again to the peers that did not answer after each
/// of `retries`; gives how many answered that they read because of it.
/// `send` gives `None` for no answer, and runs on up to `workers` threads.
pub(super) fn send_rounds<T: Sync>(
    peers: Vec<&T>,
    retries: &[Duration],
    workers: usize,
    send: impl Fn(&T) -> Option<bool> + Sync,
    mut sleep: impl FnMut(Duration),
) -> usize {
    let mut refreshed = 0_usize;
    let mut open = peers;
    for wait in std::iter::once(None).chain(retries.iter().map(Some)) {
        if let Some(wait) = wait {
            if open.is_empty() {
                break;
            }
            sleep(*wait);
        }
        let answers = send_all(&open, workers, &send);
        let mut kept = Vec::new();
        for (peer, answer) in open.into_iter().zip(answers) {
            match answer {
                Some(read) => refreshed = refreshed.saturating_add(usize::from(read)),
                None => kept.push(peer),
            }
        }
        open = kept;
    }
    refreshed
}

/// Where in the peers a joiner starts: its own place, so no peer is always
/// first and a run of unreachable peers does not starve the same ones.
pub(super) fn rotation(joiner: &str, peers: usize) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    joiner.hash(&mut hasher);
    hasher
        .finish()
        .checked_rem(u64::try_from(peers).unwrap_or(u64::MAX))
        .and_then(|place| usize::try_from(place).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_that_did_not_answer_is_told_again_after_each_wait_and_no_other() {
        let waits = Mutex::new(Vec::new());
        // Peer 1 answers at once, peer 2 on its second try, peer 3 never.
        let tries = [
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        ];
        let peers = [1_usize, 2, 3];
        let read = send_rounds(
            peers.iter().collect(),
            &[Duration::from_secs(1), Duration::from_secs(3)],
            4,
            |p| {
                let n = tries[*p].fetch_add(1, Ordering::SeqCst) + 1;
                match *p {
                    1 => Some(true),
                    2 if n >= 2 => Some(true),
                    _ => None,
                }
            },
            |d| waits.lock().expect("lock").push(d),
        );
        let tried = |i: usize| tries[i].load(Ordering::SeqCst);
        assert_eq!(read, 2);
        assert_eq!(tried(1), 1, "an answered peer is not told again");
        assert_eq!(tried(2), 2);
        assert_eq!(tried(3), 3, "an unanswering peer is told after each wait");
        assert_eq!(
            *waits.lock().expect("lock"),
            [Duration::from_secs(1), Duration::from_secs(3)]
        );
    }

    #[test]
    fn no_wait_is_made_when_every_peer_answered() {
        let mut waits = 0;
        let peers = [1_u32, 2];
        let read = send_rounds(
            peers.iter().collect(),
            &[Duration::from_secs(1)],
            2,
            |_| Some(false),
            |_| waits += 1,
        );
        assert_eq!((read, waits), (0, 0));
    }

    #[test]
    fn a_send_runs_on_several_threads_and_every_peer_is_told_once() {
        let peers: Vec<usize> = (0..64).collect();
        let seen = Mutex::new(std::collections::HashSet::new());
        let threads = Mutex::new(std::collections::HashSet::new());
        let read = send_rounds(
            peers.iter().collect(),
            &[],
            8,
            |p| {
                assert!(seen.lock().expect("lock").insert(*p), "told twice");
                threads
                    .lock()
                    .expect("lock")
                    .insert(std::thread::current().id());
                std::thread::sleep(Duration::from_millis(5));
                Some(true)
            },
            |_| {},
        );
        assert_eq!(read, 64);
        assert_eq!(seen.lock().expect("lock").len(), 64);
        assert!(
            threads.lock().expect("lock").len() > 1,
            "one thread did it all"
        );
    }

    #[test]
    fn a_joiner_starts_at_its_own_place_in_the_peers() {
        let places: std::collections::HashSet<usize> = (0..40)
            .map(|i| rotation(&format!("node-{i}"), 1000))
            .collect();
        assert!(places.len() > 20, "joiners all start together: {places:?}");
        assert!(places.iter().all(|p| *p < 1000));
        assert_eq!(rotation("n1", 500), rotation("n1", 500), "stable");
        assert_eq!(rotation("n1", 0), 0, "no peers");
    }
}
