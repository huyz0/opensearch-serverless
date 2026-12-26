//! Tests of the absent names kept by a route node.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_meta::{ChangeStripes, Snapshot};

use super::{Catalog, Found, MAX_ABSENT_AGE, MAX_PER_STRIPE, Misses, Unread};

/// A catalog whose names and stripes a test sets, counting its reads.
#[derive(Default)]
struct Fake {
    held: Mutex<HashSet<String>>,
    /// Each stripe's generation, and the generation each name changed at.
    changes: Mutex<HashMap<String, i64>>,
    generation: AtomicU64,
    broken: AtomicUsize,
    finds: AtomicUsize,
    stripes: AtomicUsize,
}

impl Fake {
    /// Creates `name`, recording it in its stripe.
    fn create(&self, name: &str) {
        self.held.lock().unwrap().insert(name.to_owned());
        let generation = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.changes
            .lock()
            .unwrap()
            .insert(name.to_owned(), i64::try_from(generation).unwrap());
    }
}

impl Fake {
    /// Records a change to `name` in its stripe, without creating it.
    fn create_change(&self, name: &str) {
        let generation = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.changes
            .lock()
            .unwrap()
            .insert(name.to_owned(), i64::try_from(generation).unwrap());
    }
}

impl Catalog for Arc<Fake> {
    fn find(&self, name: &str) -> Result<Found, String> {
        self.finds.fetch_add(1, Ordering::SeqCst);
        if self.broken.load(Ordering::SeqCst) > 0 {
            return Err("down".into());
        }
        Ok(if self.held.lock().unwrap().contains(name) {
            Found::Present
        } else {
            Found::Absent
        })
    }

    fn stripe(&self, stripe: usize) -> Result<Snapshot, String> {
        self.stripes.fetch_add(1, Ordering::SeqCst);
        if self.broken.load(Ordering::SeqCst) > 0 {
            return Err("down".into());
        }
        // One generation counter shared by every stripe keeps the fake
        // simple: a change elsewhere only makes a stripe confirm from later.
        let generation = i64::try_from(self.generation.load(Ordering::SeqCst)).unwrap();
        let changed = self
            .changes
            .lock()
            .unwrap()
            .iter()
            .filter(|(n, _)| ChangeStripes::stripe_of(n) == stripe)
            .map(|(n, g)| (n.clone(), *g))
            .collect();
        Ok(Snapshot {
            epoch: 0,
            generation,
            oldest_kept: 1,
            changed,
            pending: HashSet::new(),
            read_started: Instant::now(),
        })
    }
}

struct Clock(Mutex<Instant>);

impl Clock {
    fn advance(&self, by: Duration) {
        let mut at = self.0.lock().unwrap();
        *at = at.checked_add(by).expect("a clock within range");
    }
}

const WINDOW: Duration = Duration::from_secs(1);

fn misses() -> (Misses, Arc<Fake>, Arc<Clock>) {
    let fake = Arc::new(Fake::default());
    let clock = Arc::new(Clock(Mutex::new(Instant::now())));
    let now = Arc::clone(&clock);
    let m = Misses::new(
        Box::new(Arc::clone(&fake)),
        WINDOW,
        Box::new(move || *now.0.lock().unwrap()),
    );
    (m, fake, clock)
}

#[test]
fn an_absent_name_is_read_once_and_confirmed_by_its_stripe_once_a_window() {
    let (m, fake, clock) = misses();
    for _ in 0..100 {
        assert!(m.absent("stock-logs"));
    }
    assert_eq!(fake.finds.load(Ordering::SeqCst), 1);
    assert_eq!(fake.stripes.load(Ordering::SeqCst), 1);
    for _ in 0..5 {
        clock.advance(WINDOW);
        for _ in 0..10 {
            assert!(m.absent("stock-logs"));
        }
    }
    assert_eq!(fake.finds.load(Ordering::SeqCst), 1, "never read again");
    assert_eq!(
        fake.stripes.load(Ordering::SeqCst),
        6,
        "one stripe read a window"
    );
}

#[test]
fn a_create_is_seen_within_one_window() {
    let (m, fake, clock) = misses();
    assert!(m.absent("logs"));
    fake.create("logs");
    // Within the window the kept answer stands.
    assert!(m.absent("logs"));
    clock.advance(WINDOW);
    assert!(!m.absent("logs"), "the stripe names the create");
    assert_eq!(fake.finds.load(Ordering::SeqCst), 2);
    // A name the catalog holds is kept too: held traffic reads no register.
    for _ in 0..10 {
        assert!(!m.absent("logs"));
    }
    clock.advance(WINDOW);
    assert!(!m.absent("logs"));
    assert_eq!(fake.finds.load(Ordering::SeqCst), 2);
    assert_eq!(m.finds(), 2);
}

#[test]
fn a_deleted_name_is_read_again_once_its_stripe_names_the_delete() {
    let (m, fake, clock) = misses();
    fake.create("logs");
    assert!(!m.absent("logs"));
    fake.held.lock().unwrap().remove("logs");
    fake.create_change("logs");
    clock.advance(WINDOW);
    assert!(m.absent("logs"));
    assert_eq!(fake.finds.load(Ordering::SeqCst), 2);
}

#[test]
fn an_absent_name_is_read_again_past_its_age_whatever_the_stripe_says() {
    let (m, fake, clock) = misses();
    assert!(m.absent("logs"));
    // A create no stripe recorded: a restore, or a node without the setting.
    fake.held.lock().unwrap().insert("logs".into());
    clock.advance(WINDOW);
    assert!(m.absent("logs"), "the stripe proves nothing changed");
    clock.advance(MAX_ABSENT_AGE);
    assert!(!m.absent("logs"), "past its age it is read again");
}

#[test]
fn register_reads_past_the_budget_are_not_made_and_say_so() {
    let fake = Arc::new(Fake::default());
    let clock = Arc::new(Clock(Mutex::new(Instant::now())));
    let now = Arc::clone(&clock);
    let m = Misses::new(
        Box::new(Arc::clone(&fake)),
        WINDOW,
        Box::new(move || *now.0.lock().unwrap()),
    )
    .with_reads_per_second(Arc::new(AtomicU64::new(3)));
    let answers: Vec<_> = (0..5).map(|i| m.look(&format!("random-{i}"))).collect();
    let absent = Ok(Found::Absent);
    let spent = Err(Unread::Budget);
    assert_eq!(answers, [absent, absent, absent, spent, spent]);
    assert_eq!(fake.finds.load(Ordering::SeqCst), 3);
    clock.advance(Duration::from_secs(1));
    assert!(m.absent("random-9"));
}

#[test]
fn a_change_to_another_name_keeps_a_name_confirmed() {
    let (m, fake, clock) = misses();
    assert!(m.absent("logs"));
    fake.create("other");
    clock.advance(WINDOW);
    assert!(m.absent("logs"));
    assert_eq!(fake.finds.load(Ordering::SeqCst), 1);
}

#[test]
fn a_read_that_fails_answers_not_known() {
    let (m, fake, clock) = misses();
    fake.broken.store(1, Ordering::SeqCst);
    assert_eq!(m.look("logs"), Err(Unread::Failed));
    fake.broken.store(0, Ordering::SeqCst);
    assert!(m.absent("logs"));
    clock.advance(WINDOW);
    fake.broken.store(1, Ordering::SeqCst);
    assert_eq!(
        m.look("logs"),
        Err(Unread::Failed),
        "an unconfirmed stripe proves nothing"
    );
}

#[test]
fn a_full_stripe_is_emptied_and_never_grows_past_its_bound() {
    let (m, fake, _) = misses();
    let stripe = ChangeStripes::stripe_of("n-0");
    let same: Vec<String> = (0..)
        .map(|i| format!("n-{i}"))
        .filter(|n| ChangeStripes::stripe_of(n) == stripe)
        .take(MAX_PER_STRIPE + 1)
        .collect();
    for name in &same {
        assert!(m.absent(name));
    }
    let kept = m.stripes[stripe].lock().unwrap().entries.len();
    assert_eq!(kept, 1, "emptied at the bound, then the last one kept");
    assert!(m.absent(&same[0]));
    assert_eq!(fake.finds.load(Ordering::SeqCst), MAX_PER_STRIPE + 2);
}
