//! Held metadata: fixed text checked at start, fetched text replaced, kept on failure until stale.

use std::sync::atomic::{AtomicU64, AtomicUsize};

use super::*;
use crate::security_saml::test_idp::{IDP, Idp as TestIdp};

fn clock() -> (WallClock, Arc<AtomicU64>) {
    let at = Arc::new(AtomicU64::new(1_000));
    let read = Arc::clone(&at);
    (Arc::new(move || read.load(Ordering::SeqCst)), at)
}

#[test]
fn fixed_metadata_is_checked_once_and_never_fetched() {
    let idp = TestIdp::new();
    let (now, _) = clock();
    let live = Live::fixed(
        idp.metadata("https://i/sso", None).as_bytes(),
        IDP,
        Arc::clone(&now),
    )
    .unwrap();
    assert_eq!(live.current().unwrap().sso, "https://i/sso");
    assert_eq!(live.refresh(), Ok(()));
    live.spawn();
    assert_eq!(live.last_error(), None);
    assert!(Live::fixed(b"<x/>", IDP, now).is_err());
}

#[test]
fn fetched_metadata_is_replaced_and_kept_until_stale() {
    let idp = TestIdp::new();
    let body = Arc::new(Mutex::new(Ok(idp
        .metadata("https://i/one", None)
        .into_bytes())));
    let served = Arc::clone(&body);
    let fetch: Fetch = Arc::new(move |url| {
        assert_eq!(url, "https://i/md");
        served.lock().unwrap().clone()
    });
    let (now, at) = clock();
    let live = Live::fetched("https://i/md", IDP, fetch, now);
    assert_eq!(live.current(), None, "nothing until the first fetch");
    live.refresh().unwrap();
    assert_eq!(live.current().unwrap().sso, "https://i/one");
    *body.lock().unwrap() = Ok(idp.metadata("https://i/two", None).into_bytes());
    live.refresh().unwrap();
    assert_eq!(live.current().unwrap().sso, "https://i/two");
    *body.lock().unwrap() = Err("down".to_owned());
    at.store(1_000 + MAX_STALE_SECS - 1, Ordering::SeqCst);
    assert_eq!(live.refresh(), Err("down".to_owned()));
    assert_eq!(live.last_error().as_deref(), Some("down"));
    assert!(live.current().is_some(), "the last good copy is kept");
    at.store(1_000 + MAX_STALE_SECS, Ordering::SeqCst);
    assert!(live.refresh().is_err());
    assert_eq!(live.current(), None, "dropped once stale");
    *body.lock().unwrap() = Ok(b"<x/>".to_vec());
    assert!(live.refresh().unwrap_err().contains("does not describe"));
    *body.lock().unwrap() = Ok(idp.metadata("https://i/three", None).into_bytes());
    live.refresh().unwrap();
    assert_eq!(live.last_error(), None);
}

#[test]
fn the_task_fetches_at_start_and_again_after_its_interval() {
    let idp = TestIdp::new();
    let xml = idp.metadata("https://i/sso", None).into_bytes();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let fetch: Fetch = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(xml.clone())
    });
    let (now, _) = clock();
    let live = Live::fetched("https://i/md", IDP, fetch, now);
    live.spawn_every(Duration::from_millis(20), Duration::from_secs(3_600));
    for _ in 0..500 {
        if calls.load(Ordering::SeqCst) >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(calls.load(Ordering::SeqCst) >= 2);
    assert!(live.current().is_some());
    drop(live);
    let settled = calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        calls.load(Ordering::SeqCst) <= settled + 1,
        "the task ends with its last handle"
    );
}

#[test]
fn while_nothing_is_held_the_task_retries_sooner() {
    let idp = TestIdp::new();
    let xml = idp.metadata("https://i/sso", None).into_bytes();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    // The first fetch fails, as when the IdP is down while the node starts.
    let fetch: Fetch = Arc::new(move |_| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            Err("down".to_owned())
        } else {
            Ok(xml.clone())
        }
    });
    let (now, _) = clock();
    let live = Live::fetched("https://i/md", IDP, fetch, now);
    live.spawn_every(Duration::from_secs(3_600), Duration::from_millis(20));
    for _ in 0..500 {
        if live.current().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        live.current().is_some(),
        "held after the retry, long before the interval"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "once held, the interval applies"
    );
}

#[test]
fn dropping_the_metadata_ends_its_task_at_once() {
    let idp = TestIdp::new();
    let xml = idp.metadata("https://i/sso", None).into_bytes();
    let (now, _) = clock();
    let fetch: Fetch = Arc::new(move |_| Ok(xml.clone()));
    let live = Live::fetched("https://i/md", IDP, fetch, now);
    let ended = Arc::new(AtomicUsize::new(0));
    let stop = Arc::clone(&live.stop);
    let watched = Arc::clone(&ended);
    live.spawn_every(Duration::from_secs(3_600), Duration::from_secs(3_600));
    for _ in 0..500 {
        if live.current().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let watcher = std::thread::spawn(move || {
        // Stopped well before the hour the task would otherwise sleep.
        if stop.wait(Duration::from_secs(30)) {
            watched.store(1, Ordering::SeqCst);
        }
    });
    drop(live);
    watcher.join().unwrap();
    assert_eq!(ended.load(Ordering::SeqCst), 1);
}
