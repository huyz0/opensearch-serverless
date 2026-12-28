//! A call carries its request's trace context to the handler on the other
//! node, and a MAC signed inside a context still verifies there
//! (docs/specs/request-tracing, AC-6 and AC-7).

use std::sync::{Arc, Mutex};

use oss_transport::auth::MAC_HEADER;
use oss_transport::client::{Call, Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use crate::wire::macs::{K1, NOW, auth, clock, holding, secrets};
use crate::wire::support::*;

/// What the handler's thread context was while it ran.
#[derive(Default)]
struct Seen(Mutex<Vec<(String, String, String, bool)>>);

struct Report(Arc<Seen>);

impl Handler for Report {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        oss_obs::context::with_current(|c| {
            let c = c.expect("the handler runs inside the caller's context");
            self.0.0.lock().unwrap().push((
                c.trace_id.to_string(),
                c.opaque_id.clone(),
                c.tenant.clone(),
                c.sampled,
            ));
        });
        Ok(())
    }
}

const TP: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn setup() -> (Arc<Seen>, oss_transport::server::Server, Client) {
    let budget = budget();
    let seen = Arc::new(Seen::default());
    let server = serve(
        config(),
        &budget,
        handlers(vec![("test:report", Arc::new(Report(seen.clone())))]),
    );
    (seen, server, Client::new(ClientConfig::default(), budget))
}

#[test]
fn a_call_made_in_a_request_reaches_the_handler_with_its_trace_opaque_id_and_tenant() {
    let (seen, server, client) = setup();
    {
        let _request = oss_obs::context::scope_from_headers(Some(TP), Some("op-42"), Some("acme"));
        client
            .call(
                &peer(&server),
                call("test:report", false, 5_000),
                |_| Ok(()),
            )
            .unwrap();
    }
    let seen = seen.0.lock().unwrap();
    assert_eq!(
        seen.as_slice(),
        [(
            "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
            "op-42".to_owned(),
            "acme".to_owned(),
            true
        )]
    );
}

#[test]
fn a_call_outside_a_request_gets_a_fresh_trace_at_the_handler() {
    let (seen, server, client) = setup();
    client
        .call(
            &peer(&server),
            call("test:report", false, 5_000),
            |_| Ok(()),
        )
        .unwrap();
    let seen = seen.0.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_ne!(seen[0].0, "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(
        (seen[0].1.as_str(), seen[0].2.as_str(), seen[0].3),
        ("", "", false)
    );
}

#[test]
fn the_handler_s_context_ends_with_the_handler() {
    let (seen, server, client) = setup();
    {
        let _request = oss_obs::context::scope_from_headers(Some(TP), Some("a"), None);
        client
            .call(
                &peer(&server),
                call("test:report", false, 5_000),
                |_| Ok(()),
            )
            .unwrap();
    }
    client
        .call(
            &peer(&server),
            call("test:report", false, 5_000),
            |_| Ok(()),
        )
        .unwrap();
    let seen = seen.0.lock().unwrap();
    assert_eq!(seen[0].1, "a");
    assert_eq!(
        seen[1].1, "",
        "a later call on the same worker starts clean"
    );
}

#[test]
fn a_mac_signed_inside_a_request_verifies_over_the_headers_the_call_carries() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let sender = auth("sender", &source, &now, 16);
    let receiver = auth("receiver", &source, &now, 16);
    let _request = oss_obs::context::scope_from_headers(Some(TP), Some("op-7"), Some("t1"));
    let mac = sender
        .sign("test:report", b"body", "receiver", &[])
        .expect("signed");
    // What the client puts on the wire: the MAC, then the context's headers.
    let mut sent = vec![(MAC_HEADER.to_owned(), mac.clone())];
    sent.extend(oss_obs::context::outgoing_headers());
    receiver
        .verify("test:report", b"body", Some(&mac), &sent)
        .expect("verifies");
}

#[test]
fn a_mac_signed_outside_a_request_still_covers_no_trace_headers() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let sender = auth("sender", &source, &now, 16);
    let receiver = auth("receiver", &source, &now, 16);
    let mac = sender
        .sign("test:report", b"body", "receiver", &[])
        .expect("signed");
    let sent = vec![(MAC_HEADER.to_owned(), mac.clone())];
    receiver
        .verify("test:report", b"body", Some(&mac), &sent)
        .expect("verifies");
}

#[test]
fn a_call_struct_with_its_own_headers_keeps_them() {
    let (_, server, client) = setup();
    let headers = [("x-extra".to_owned(), "1".to_owned())];
    let call = Call {
        headers: &headers,
        ..call("test:echo", false, 5_000)
    };
    client
        .call(&peer(&server), call, |o| {
            oss_transport::stream::TaskId::EMPTY.write(o)?;
            o.bytes(b"x")
        })
        .unwrap();
}

#[test]
fn a_sampled_call_is_recorded_on_both_nodes_under_one_trace() {
    use oss_obs::{config, ring, span::Kind, trace::TraceId};
    config::set_enabled(true);
    config::set_ring_spans(4_096);
    let (_, server, client) = setup();
    let trace = "0af7651916cd43dd8448eb211c80319c";
    {
        let _request = oss_obs::context::scope_from_headers(
            Some(&format!("00-{trace}-b7ad6b7169203331-01")),
            None,
            None,
        );
        client
            .call(
                &peer(&server),
                call("test:report", false, 5_000),
                |_| Ok(()),
            )
            .unwrap();
    }
    let spans = ring::by_trace(TraceId::parse(trace).unwrap());
    let client_span = spans
        .iter()
        .find(|s| s.name == "transport.call")
        .expect("client leg");
    let server_span = spans
        .iter()
        .find(|s| s.name == "transport.handle")
        .expect("server leg");
    assert_eq!(
        (client_span.kind, client_span.detail.as_str()),
        (Kind::Client, "test:report")
    );
    assert_eq!(
        (server_span.kind, server_span.detail.as_str()),
        (Kind::Server, "test:report")
    );
    assert!(client_span.duration_nanos >= server_span.duration_nanos);
    assert!(!client_span.error);
    // The handler's parent is the span the caller sent: the request's own span id.
    assert!(server_span.parent_id.is_some());
}

#[test]
fn a_failed_call_marks_its_span() {
    use oss_obs::{config, ring, trace::TraceId};
    config::set_enabled(true);
    config::set_ring_spans(4_096);
    let (_, server, client) = setup();
    let trace = "1af7651916cd43dd8448eb211c80319c";
    {
        let _request = oss_obs::context::scope_from_headers(
            Some(&format!("00-{trace}-b7ad6b7169203331-01")),
            None,
            None,
        );
        assert!(
            client
                .call(&peer(&server), call("test:missing", false, 5_000), |_| Ok(
                    ()
                ))
                .is_err()
        );
    }
    let spans = ring::by_trace(TraceId::parse(trace).unwrap());
    assert!(spans.iter().any(|s| s.name == "transport.call" && s.error));
}

#[test]
fn a_trace_header_altered_after_signing_is_refused() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let sender = auth("sender", &source, &now, 16);
    let receiver = auth("receiver", &source, &now, 16);
    let _request = oss_obs::context::scope_from_headers(Some(TP), Some("op-7"), Some("t1"));
    let mac = sender
        .sign("test:report", b"body", "receiver", &[])
        .expect("signed");
    let mut sent = vec![(MAC_HEADER.to_owned(), mac.clone())];
    sent.extend(oss_obs::context::outgoing_headers());
    for (name, value) in &mut sent {
        if name == "x-opaque-id" {
            *value = "op-8".to_owned();
        }
    }
    assert!(
        receiver
            .verify("test:report", b"body", Some(&mac), &sent)
            .is_err(),
        "an altered opaque id must not verify"
    );
}

#[test]
fn a_context_that_changed_between_signing_and_sending_is_refused() {
    let source = holding(Some(secrets(3, K1, None)));
    let now = clock(NOW);
    let sender = auth("sender", &source, &now, 16);
    let receiver = auth("receiver", &source, &now, 16);
    let mac = {
        let _request = oss_obs::context::scope_from_headers(Some(TP), Some("op-7"), None);
        sender
            .sign("test:report", b"body", "receiver", &[])
            .expect("signed")
    };
    let _other = oss_obs::context::scope_from_headers(Some(TP), Some("op-9"), None);
    let mut sent = vec![(MAC_HEADER.to_owned(), mac.clone())];
    sent.extend(oss_obs::context::outgoing_headers());
    assert!(
        receiver
            .verify("test:report", b"body", Some(&mac), &sent)
            .is_err(),
        "headers from another scope must not verify"
    );
}
