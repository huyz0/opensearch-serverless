use super::*;

#[test]
fn cat_help_on_a_standalone_reader_describes_its_routes() {
    let node = crate::support::start();
    let reply = crate::support::request(node.addr(), "GET", "/_cat", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    #[cfg(feature = "coordinator")]
    assert_eq!(reply.text(), "=^.^=\n/_cat/count\n/_cat/count/{index}\n");
    #[cfg(not(feature = "coordinator"))]
    assert_eq!(reply.text(), "=^.^=\n");
}

#[test]
fn cat_help_lists_served_paths_as_plain_text_and_never_reads_the_store() {
    let (node, store, budget) = assembled_with(&config(), 256 << 20);
    assert!(
        node.router()
            .live_routes()
            .contains(&(Some(oss_rest::Method::Get), "/_cat"))
    );
    let r = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("listener"),
            support::server_config(),
            &budget,
        )
        .expect("starts");
    let counts = || {
        S3Op::ALL
            .iter()
            .map(|&op| store.meter().count(op))
            .collect::<Vec<_>>()
    };
    let before = counts();
    let help = call(&r, "GET", "/_cat", None);
    assert_eq!(help.status, 200, "{}", help.text());
    assert_eq!(
        help.header("Content-Type"),
        Some("text/plain; charset=UTF-8")
    );
    assert!(help.text().starts_with("=^.^=\n"));
    assert_eq!(
        help.text()
            .lines()
            .any(|line| line == "/_cat/count/{index}"),
        cfg!(feature = "coordinator")
    );
    assert!(!help.text().lines().any(|line| line == "/_cat/allocation"));
    assert_eq!(call(&r, "GET", "/_cat?format=json", None).body, help.body);

    for option in ["pretty", "human", "error_trace"] {
        let empty = call(&r, "GET", &format!("/_cat?{option}="), None);
        assert_eq!(empty.status, 200, "{}", empty.text());
        assert_eq!(empty.body, help.body);
        let invalid = call(&r, "GET", &format!("/_cat?{option}=maybe"), None);
        assert_eq!(invalid.status, 400, "{}", invalid.text());
        let error: serde_json::Value = serde_json::from_slice(&invalid.body).expect("JSON");
        assert_eq!(
            error["error"]["reason"],
            "Failed to parse value [maybe] as only [true] or [false] are allowed."
        );
    }
    let refused = call(&r, "GET", "/_cat?help=true", None);
    assert_eq!(refused.status, 400, "{}", refused.text());
    let error: serde_json::Value = serde_json::from_slice(&refused.body).expect("JSON");
    assert_eq!(
        error["error"]["reason"],
        "request [/_cat] contains unrecognized parameter: [help]"
    );
    assert_eq!(counts(), before);
}
