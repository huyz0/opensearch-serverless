//! One thread per node looking at its groups once a second ([ADR 0909] P8):
//! a replica that is stuck while it leads tells its group so once, so a
//! quiet group elects another leader instead of waiting for a call.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::GroupSet;

/// How often the groups are looked at.
const EVERY: Duration = Duration::from_secs(1);

/// The node's watchdog over its groups' drivers.
pub struct Watchdog {
    stop: Arc<(Mutex<bool>, Condvar)>,
    join: Mutex<Option<JoinHandle<()>>>,
}

// One look: nudges for leaders newly stuck; `told` keeps the term each
// stuck group was nudged in, so a stall is told once.
fn look(groups: &GroupSet, told: &mut HashMap<u64, u64>) {
    let mut stuck = Vec::new();
    for id in groups.ids() {
        let Some(service) = groups.get(id).and_then(|e| e.slot.get()) else {
            continue;
        };
        if !service.stuck() {
            continue;
        }
        stuck.push(id);
        let status = service.status();
        if tell(told, id, status.leader, status.term) {
            oss_obs::warn!(
                "a state group's leader is stuck; its group is told",
                group = id,
                term = status.term
            );
            service.nudge(status.term);
        }
    }
    told.retain(|id, _| stuck.contains(id));
}

// Whether stuck group `id` is to be told now: only while it leads, once a
// term; notes it told.
fn tell(told: &mut HashMap<u64, u64>, id: u64, leader: bool, term: u64) -> bool {
    if !leader || told.get(&id) == Some(&term) {
        return false;
    }
    // ALLOC: one entry a group this node holds.
    told.insert(id, term);
    true
}

impl Watchdog {
    /// Starts the watchdog over `groups`.
    ///
    /// # Errors
    /// The thread could not be spawned.
    pub fn start(groups: Arc<GroupSet>) -> std::io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let s = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("state-watchdog".to_owned())
            .spawn(move || {
                let mut told = HashMap::new();
                loop {
                    {
                        let (lock, cv) = &*s;
                        let held = lock.lock().unwrap_or_else(PoisonError::into_inner);
                        let (held, _) = cv
                            .wait_timeout_while(held, EVERY, |stopped| !*stopped)
                            .unwrap_or_else(PoisonError::into_inner);
                        if *held {
                            return;
                        }
                    }
                    look(&groups, &mut told);
                }
            })?;
        Ok(Self {
            stop,
            join: Mutex::new(Some(join)),
        })
    }

    /// Stops the thread and waits for it.
    pub fn stop(&self) {
        let (lock, cv) = &*self.stop;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        cv.notify_all();
        let join = self
            .join
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(j) = join {
            let _ = j.join();
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stuck_leader_is_told_once_a_term_and_a_follower_never() {
        let mut told = HashMap::new();
        assert!(!tell(&mut told, 7, false, 3), "a stuck follower");
        assert!(tell(&mut told, 7, true, 3));
        assert!(!tell(&mut told, 7, true, 3), "once a stall");
        assert!(tell(&mut told, 7, true, 4), "again in a new term");
        assert!(tell(&mut told, 8, true, 4), "each group on its own");
        // Unstuck, the group is forgotten and a later stall is told again.
        told.retain(|id, _| *id == 8);
        assert!(tell(&mut told, 7, true, 4));
    }
}
