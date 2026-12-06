use super::*;

#[test]
fn stock_json_format_fallback_works_without_a_route_parameter() {
    let server = start(small(), router());
    let mut client = Client::connect(server.local_addr());
    let expected = client.request(&get("/logs/_search?q=match"));
    for format in ["json", "JSON", "", "does-not-exist", "application%2Fjson"] {
        let reply = client.request(&get(&format!("/logs/_search?q=match&format={format}")));
        assert_eq!(reply.status, 200, "{format}: {}", reply.json());
        assert_eq!(reply.header("content-type"), Some(JSON));
        assert_eq!(reply.json(), expected.json());
    }
    let unknown = client.request(&get("/logs/_search?format=json&zzz=1"));
    assert_eq!(unknown.status, 400);
    assert_eq!(
        unknown.json()["error"]["reason"],
        "request [/logs/_search] contains unrecognized parameter: [zzz]",
    );
    server.shutdown();
}

#[test]
fn unsupported_shared_formats_do_not_execute_the_handler() {
    let router = Router::new()
        .route(
            Method::Get,
            "/json",
            &[],
            |_: &mut Request<'_>, _: &mut Response<'_>| {
                panic!("an unsupported format must be refused before invoking the handler")
            },
        )
        .expect("JSON route")
        .route_with_deferred_query_params(
            Method::Get,
            "/deferred",
            &[],
            |_: &mut Request<'_>, _: &mut Response<'_>| {
                panic!(
                    "deferred routes must still reject unsupported response formats before dispatch"
                )
            },
        )
        .expect("deferred route");
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    for (path, format) in [("json", "yaml"), ("json", "CBOR"), ("deferred", "smile")] {
        let reply = client.request(&get(&format!("/{path}?format={format}")));
        assert_eq!(reply.status, 501, "{format}: {}", reply.json());
        assert_eq!(reply.json()["error"]["type"], "unsupported_response_format");
    }
    server.shutdown();
}

#[test]
fn a_route_that_declares_format_controls_the_response() {
    let router = Router::new()
        .route(
            Method::Get,
            "/cat",
            &["format"],
            |req: &mut Request<'_>, resp: &mut Response<'_>| {
                let format = req.param("format").expect("format");
                resp.send(200, "text/plain; charset=UTF-8", format.as_bytes())
            },
        )
        .expect("route");
    let server = start(small(), router);
    let mut client = Client::connect(server.local_addr());
    let reply = client.request(&get("/cat?format=yaml"));
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.header("content-type"),
        Some("text/plain; charset=UTF-8")
    );
    assert_eq!(reply.body.as_slice(), b"yaml");
    server.shutdown();
}
