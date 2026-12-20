use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::AddressBook;

const AT: &str = "127.0.0.1:9300";
const SECOND: Duration = Duration::from_secs(1);

/// A book listing `n1` at [`AT`], whose handshake there names `answers`;
/// the handshakes counted in the second value.
fn book(answers: &'static str) -> (AddressBook, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let made = AddressBook::new(
        &[("n1".to_owned(), AT.to_owned())],
        Box::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Some((answers.to_owned(), "e7".to_owned()))
        }),
        Box::new(|text| text.parse::<SocketAddr>().ok()),
    );
    (made, asked)
}

#[test]
fn a_listed_voter_is_confirmed_by_its_handshake_and_remembered() {
    let (book, asked) = book("n1");
    assert!(book.remembered("n1").is_none());
    let found = book.confirm("n1", SECOND).expect("confirmed");
    assert_eq!(found.ephemeral_id, "e7");
    assert_eq!(found.address.to_string(), AT);
    assert_eq!(book.remembered("n1"), Some(found));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    book.forget("n1");
    assert!(book.remembered("n1").is_none());
}

#[test]
fn another_node_at_the_address_is_not_taken_for_the_voter() {
    let (book, _) = book("n9");
    assert!(book.confirm("n1", SECOND).is_none());
    assert!(book.remembered("n1").is_none());
}

#[test]
fn an_unlisted_node_or_an_address_that_does_not_resolve_is_not_asked() {
    let (book, asked) = book("n1");
    assert!(book.confirm("n2", SECOND).is_none());
    let unresolved = AddressBook::new(
        &[("n1".to_owned(), "nowhere:1".to_owned())],
        Box::new(|_, _| Some(("n1".to_owned(), "e".to_owned()))),
        Box::new(|_| None),
    );
    assert!(unresolved.confirm("n1", SECOND).is_none());
    assert!(!book.is_empty());
    assert!(AddressBook::new(&[], Box::new(|_, _| None), Box::new(|_| None)).is_empty());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[test]
fn a_confirmation_waits_no_longer_than_the_call_allows() {
    let given = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&given);
    let book = AddressBook::new(
        &[("n1".to_owned(), AT.to_owned())],
        Box::new(move |_, deadline| {
            *seen.lock().unwrap() = Some(deadline);
            None
        }),
        Box::new(|text| text.parse::<SocketAddr>().ok()),
    );
    let asked = Instant::now();
    assert!(book.confirm("n1", Duration::from_millis(50)).is_none());
    let deadline = given.lock().unwrap().expect("asked");
    assert!(
        deadline <= asked + Duration::from_millis(60),
        "{:?}",
        deadline - asked
    );
}

#[test]
fn an_address_that_did_not_confirm_is_not_asked_again_at_once() {
    let (book, asked) = book("n9");
    assert!(book.confirm("n1", SECOND).is_none());
    assert!(book.confirm("n1", SECOND).is_none());
    assert_eq!(asked.load(Ordering::SeqCst), 1, "one probe a window");
}
