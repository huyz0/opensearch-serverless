//! What a node checks before it looks into a group it was never told of:
//! the root's answers, the groups refused lately with a growing pause, and a
//! burst allowance a sender.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use super::{FIRST_DENIAL, LONGEST_DENIAL, MAX_DENIED, Roots};

/// The root's answers, and the groups refused lately.
#[derive(Default)]
pub struct Verify {
    pub(super) roots: RwLock<Option<Arc<dyn Roots>>>,
    pub(super) denied: Mutex<HashMap<u64, (Instant, Duration)>>,
    // Frames about unverified groups a sender may still send: tokens and
    // when they were counted.
    pub(super) buckets: Mutex<HashMap<String, (u32, Instant)>>,
}

/// A sender's burst of unverified frames, and the pause that earns one back.
pub(super) const BURST: u32 = 8;
const REFILL: Duration = Duration::from_secs(1);

impl Verify {
    pub(super) fn roots(&self) -> Option<Arc<dyn Roots>> {
        self.roots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    // Whether `sender` may be looked into now: eight at once, then one a
    // second. Senders are signed cluster nodes (configured or in the pool),
    // so the table is bounded by the cluster.
    pub(super) fn allow(&self, sender: &str) -> bool {
        let mut map = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if map.len() >= MAX_DENIED && !map.contains_key(sender) {
            // Full buckets are forgotten first: a sender that comes back
            // starts full anyway.
            map.retain(|_, (tokens, _)| *tokens < BURST);
            if map.len() >= MAX_DENIED {
                return false;
            }
        }
        let (tokens, at) = map.entry(sender.to_owned()).or_insert((BURST, now));
        let earned = u32::try_from(
            now.saturating_duration_since(*at)
                .as_millis()
                .checked_div(REFILL.as_millis())
                .unwrap_or(0),
        )
        .unwrap_or(u32::MAX);
        if earned > 0 {
            *tokens = tokens.saturating_add(earned).min(BURST);
            *at = at.checked_add(REFILL.saturating_mul(earned)).unwrap_or(now);
        }
        if *tokens == 0 {
            return false;
        }
        *tokens = tokens.saturating_sub(1);
        true
    }

    pub(super) fn denied(&self, group: u64) -> bool {
        self.denied
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&group)
            .is_some_and(|(until, _)| Instant::now() < *until)
    }

    pub(super) fn deny(&self, group: u64) {
        let mut map = self.denied.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() >= MAX_DENIED {
            // Lapsed refusals go first, then the one that lapses soonest.
            let now = Instant::now();
            map.retain(|_, (until, _)| *until > now);
            if map.len() >= MAX_DENIED
                && let Some(soonest) = map.iter().min_by_key(|(_, (u, _))| *u).map(|(g, _)| *g)
            {
                map.remove(&soonest);
            }
        }
        let wait = map.get(&group).map_or(FIRST_DENIAL, |(_, w)| {
            w.saturating_mul(2).min(LONGEST_DENIAL)
        });
        let until = Instant::now()
            .checked_add(wait)
            .unwrap_or_else(Instant::now);
        map.insert(group, (until, wait));
    }
}
