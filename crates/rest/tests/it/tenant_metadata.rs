//! Every request stage reads the same bounded raw tenant selection.

use crate::support;

use std::sync::{Arc, Mutex};

use oss_rest::{
    Admission, Authorization, Authorizer, Denial, Guard, Method, Request, Response, Router, Verdict,
};
use support::{Client, small, start};

struct Seen(Arc<Mutex<Vec<String>>>);

impl Guard for Seen {
    fn admit(&self, request: &Admission<'_>) -> Verdict {
        self.0
            .lock()
            .expect("observations")
            .push(format!("{:?}", request.tenant()));
        Verdict::Allow(None)
    }
}

impl Authorizer for Seen {
    fn authorize(&self, request: &Authorization<'_>) -> Option<Denial> {
        self.0
            .lock()
            .expect("observations")
            .push(format!("{:?}", request.tenant()));
        None
    }
}

#[test]
fn admission_authorization_and_handler_agree_on_raw_tenant_headers() {
    let observations = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::new(Seen(Arc::clone(&observations)));
    let handler = Arc::clone(&observations);
    let router = Router::new()
        .route(
            Method::Get,
            "/tenant",
            &[],
            move |request: &mut Request<'_>, response: &mut Response<'_>| {
                let tenant = format!("{:?}", request.tenant());
                handler.lock().expect("observations").push(tenant.clone());
                response.send(200, "text/plain; charset=UTF-8", tenant.as_bytes())
            },
        )
        .expect("route")
        .with_guard(Arc::clone(&seen) as Arc<dyn Guard>)
        .with_authorizer(seen as Arc<dyn Authorizer>);
    let server = start(small(), router);
    let longest = "z".repeat(256);
    let maximum = format!("securitytenant: {longest}\r\n");
    let too_long = format!("securitytenant: {}\r\n", "z".repeat(257));
    for (headers, expected) in [
        (&b""[..], "Absent".to_owned()),
        (&b"securitytenant:\r\n"[..], "Named(\"\")".to_owned()),
        (
            &b"SeCuRiTyTeNaNt: team-a\r\n"[..],
            "Named(\"team-a\")".to_owned(),
        ),
        (
            &b"securitytenant: global\r\nsecuritytenant: global\r\n"[..],
            "Malformed".to_owned(),
        ),
        (
            &b"securitytenant: global\r\nSECURITYTENANT: other\r\n"[..],
            "Malformed".to_owned(),
        ),
        (&b"securitytenant: a\tb\r\n"[..], "Malformed".to_owned()),
        (
            &b"securitytenant: a\xc2\x85b\r\n"[..],
            "Malformed".to_owned(),
        ),
        (maximum.as_bytes(), format!("Named({longest:?})")),
        (too_long.as_bytes(), "Malformed".to_owned()),
    ] {
        let mut raw = b"GET /tenant HTTP/1.1\r\nHost: t\r\n".to_vec();
        raw.extend_from_slice(headers);
        raw.extend_from_slice(b"\r\n");
        let mut client = Client::connect(server.local_addr());
        let reply = client.request(&raw);
        assert_eq!(reply.status, 200, "{expected}");
        assert_eq!(reply.body, expected.as_bytes());
        let stages = std::mem::take(&mut *observations.lock().expect("observations"));
        assert_eq!(stages, vec![expected; 3]);
    }
    // Invalid encoding and illegal HTTP control bytes never reach admission.
    // The raw tenant parser's unit tests retain its own invalid-byte boundary.
    for headers in [
        &b"securitytenant: \xff\r\n"[..],
        &b"securitytenant: \xc3(\r\n"[..],
        &b"securitytenant: a\0b\r\n"[..],
    ] {
        let mut raw = b"GET /tenant HTTP/1.1\r\nHost: t\r\n".to_vec();
        raw.extend_from_slice(headers);
        raw.extend_from_slice(b"\r\n");
        let mut client = Client::connect(server.local_addr());
        let reply = client.request(&raw);
        assert_eq!(reply.status, 400);
        assert!(observations.lock().expect("observations").is_empty());
    }
    server.shutdown();
}
