// ARITH: test counts are small.
#![allow(clippy::arithmetic_side_effects)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::ProcessGate;
use crate::state_role::AddressBook;

/// A gate over a book listing `n1`, whose address answers as the process
/// `answers` holds (after `delay`), the handshakes counted.
fn gate(
    answers: &Arc<Mutex<&'static str>>,
    delay: Duration,
) -> (Arc<ProcessGate>, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let (counted, answers) = (Arc::clone(&asked), Arc::clone(answers));
    let book = AddressBook::new(
        &[("n1".to_owned(), "127.0.0.1:9300".to_owned())],
        Box::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(delay);
            Some(("n1".to_owned(), (*answers.lock().unwrap()).to_owned()))
        }),
        Box::new(|text| text.parse::<SocketAddr>().ok()),
    );
    (ProcessGate::new(Arc::new(book)), asked)
}

/// Whether `process` is admitted within a few seconds of asking again.
fn admitted_soon(gate: &Arc<ProcessGate>, process: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if gate.admits("n1", process) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn a_node_not_listed_is_admitted_with_no_handshake() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, asked) = gate(&answers, Duration::ZERO);
    assert!(gate.admits("n9", "anything"));
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[test]
fn only_the_process_at_the_listed_address_is_admitted_once_confirmed() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, asked) = gate(&answers, Duration::ZERO);
    // First message: refused while the address is asked.
    assert!(!gate.admits("n1", "e1"));
    assert!(admitted_soon(&gate, "e1"));
    let handshakes = asked.load(Ordering::SeqCst);
    // A second process under the same node id, elsewhere: never admitted.
    // Its refusals ask the address again at most once a second, and the
    // address still names e1.
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(1_500) {
        assert!(!gate.admits("n1", "impostor"));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gate.admits("n1", "e1"));
    let more = asked.load(Ordering::SeqCst) - handshakes;
    assert!((1..=2).contains(&more), "{more} handshakes in 1.5 s");
}

#[test]
fn a_restarted_node_is_admitted_once_its_address_names_the_new_process() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, _) = gate(&answers, Duration::ZERO);
    assert!(admitted_soon(&gate, "e1"));
    *answers.lock().unwrap() = "e2";
    // Within a second and a bit: the address is asked at most once a second.
    assert!(admitted_soon(&gate, "e2"));
    assert!(!gate.admits("n1", "e1"), "the old process no longer");
}

#[test]
fn one_handshake_a_node_runs_at_a_time_off_the_caller() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, asked) = gate(&answers, Duration::from_millis(300));
    let started = Instant::now();
    for _ in 0..20 {
        assert!(!gate.admits("n1", "e1"));
    }
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "never blocks"
    );
    assert!(admitted_soon(&gate, "e1"));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[test]
fn a_process_taken_stays_taken_after_its_confirmation_ages_while_it_is_asked_again() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, asked) = gate(&answers, Duration::ZERO);
    assert!(admitted_soon(&gate, "e1"));
    let handshakes = asked.load(Ordering::SeqCst);
    std::thread::sleep(crate::state_role::CONFIRMED_FOR + Duration::from_millis(100));
    assert!(gate.admits("n1", "e1"), "still taken");
    let until = Instant::now() + Duration::from_secs(3);
    while asked.load(Ordering::SeqCst) == handshakes {
        assert!(Instant::now() < until, "never asked again");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(gate.admits("n1", "e1"));
    assert_eq!(
        asked.load(Ordering::SeqCst),
        handshakes + 1,
        "one handshake"
    );
}

#[test]
fn a_process_its_address_no_longer_answers_as_stops_counting_once_asked() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, _) = gate(&answers, Duration::ZERO);
    assert!(admitted_soon(&gate, "e1"));
    // The node's address now answers as another process; e1 lives on
    // elsewhere and keeps sending.
    *answers.lock().unwrap() = "e2";
    std::thread::sleep(crate::state_role::CONFIRMED_FOR + Duration::from_millis(100));
    let until = Instant::now() + Duration::from_secs(3);
    while gate.admits("n1", "e1") {
        assert!(Instant::now() < until, "the old process still counts");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(gate.admits("n1", "e2"));
}

#[test]
fn a_gate_runs_only_with_the_leases_on_the_group_and_a_voter_listed() {
    let answers = Arc::new(Mutex::new("e1"));
    let (gate, _) = gate(&answers, Duration::ZERO);
    let book = Arc::clone(&gate.book);
    assert!(ProcessGate::when(Some(&book), true).is_some());
    assert!(ProcessGate::when(Some(&book), false).is_none());
    assert!(ProcessGate::when(None, true).is_none());
}
