//! The replay cache: an action guarded as safe to redeliver is accepted
//! again within the window and never fills the cache; a full cache is
//! counted apart from a replay.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_transport::auth::{Guarded, MAC_HEADER};
use oss_transport::client::{Call, CallError, Client, ClientConfig, PeerId};
use oss_transport::stream::{Output, TaskId};

use crate::wire::macs::{K1, NOW, WINDOW, auth, clock, holding, secrets, status};
use crate::wire::support::{Echo, budget, config, peer, serve};

#[test]
fn a_redelivery_safe_check_accepts_a_header_again_and_never_fills_the_cache() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let sender = auth("s/1", &source, &now, 16);
    let receiver = auth("r/1", &source, &now, 1);
    let header = sender.sign("act", b"x", "r/1", &[]).unwrap();
    for _ in 0..3 {
        receiver
            .verify_redelivery_safe("act", b"x", Some(&header), &[])
            .unwrap();
    }
    // The cache of one still has room: the once-only check takes the header.
    receiver.verify("act", b"x", Some(&header), &[]).unwrap();
    // Every other check still holds: another action, a wrong body, the
    // window, another recipient.
    for (action, body, verifier) in [("other", &b"x"[..], &receiver), ("act", b"y", &receiver)] {
        assert_eq!(
            status(verifier.verify_redelivery_safe(action, body, Some(&header), &[])),
            403
        );
    }
    let elsewhere = auth("r/2", &source, &now, 16);
    assert_eq!(
        status(elsewhere.verify_redelivery_safe("act", b"x", Some(&header), &[])),
        403
    );
    now.store(NOW + WINDOW + 1, Ordering::SeqCst);
    assert_eq!(
        status(receiver.verify_redelivery_safe("act", b"x", Some(&header), &[])),
        403
    );
    assert_eq!(receiver.refused_full(), 0);
}

#[test]
fn a_full_cache_is_counted_and_a_replay_is_not() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let sender = auth("s/1", &source, &now, 16);
    let receiver = auth("r/1", &source, &now, 1);
    let first = sender.sign("act", b"x", "r/1", &[]).unwrap();
    receiver.verify("act", b"x", Some(&first), &[]).unwrap();
    // A replay is refused and not counted as a full cache.
    assert_eq!(status(receiver.verify("act", b"x", Some(&first), &[])), 403);
    assert_eq!(receiver.refused_full(), 0);
    // A fresh request finds the cache full: refused, and counted each time.
    for n in 1..=2 {
        let next = sender.sign("act", b"x", "r/1", &[]).unwrap();
        assert_eq!(status(receiver.verify("act", b"x", Some(&next), &[])), 403);
        assert_eq!(receiver.refused_full(), n);
    }
    // A redelivery-safe request is still accepted.
    let safe = sender.sign("act", b"x", "r/1", &[]).unwrap();
    receiver
        .verify_redelivery_safe("act", b"x", Some(&safe), &[])
        .unwrap();
}

fn signed(
    source: &Arc<crate::wire::macs::Source>,
    now: &Arc<std::sync::atomic::AtomicI64>,
) -> (Vec<u8>, String) {
    let mut request = Vec::new();
    let mut out = Output::new(&mut request, 1024);
    TaskId::EMPTY.write(&mut out).unwrap();
    out.bytes(b"again").unwrap();
    let mac = auth("s/1", source, now, 16)
        .sign("test:echo", &request, "node-1/eph-1", &[])
        .unwrap();
    (request, mac)
}

fn ask(client: &Client, peer: &PeerId, request: &[u8], mac: &str) -> Result<Vec<u8>, CallError> {
    let headers = vec![(MAC_HEADER.to_owned(), mac.to_owned())];
    let call = Call {
        action: "test:echo",
        headers: &headers,
        compress: false,
        deadline: Instant::now() + Duration::from_secs(5),
    };
    client
        .call(peer, call, |o| o.bytes(request))
        .map(|a| a.message().to_vec())
}

#[test]
fn a_redelivery_safe_guard_answers_a_resent_request_and_the_plain_guard_refuses_it() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let budget = budget();
    let client = Client::new(ClientConfig::default(), budget.clone());
    for (safe, second) in [(true, true), (false, false)] {
        let receiver = Arc::new(auth("node-1/eph-1", &source, &now, 16));
        let guard = if safe {
            Guarded::redelivery_safe(receiver, Echo)
        } else {
            Guarded::new(receiver, Echo)
        };
        let mut handlers = oss_transport::server::Handlers::new();
        handlers.insert("test:echo".into(), Arc::new(guard));
        let server = serve(config(), &budget, handlers);
        let peer = peer(&server);
        let (request, mac) = signed(&source, &now);
        assert_eq!(ask(&client, &peer, &request, &mac).unwrap(), b"again");
        let again = ask(&client, &peer, &request, &mac);
        assert_eq!(again.is_ok(), second, "{again:?}");
        // An unsigned request is refused either way.
        assert!(matches!(
            ask(&client, &peer, &request, "3:s/1:0:00:00"),
            Err(CallError::Unauthorized(_))
        ));
    }
}
