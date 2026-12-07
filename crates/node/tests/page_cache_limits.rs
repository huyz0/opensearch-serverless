//! docs/specs/page-cache-file-limits AC-3: a node that reads through (no
//! demand paging) with a heap bound and the disk tier answers as one that
//! demand-fills.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "support/mod.rs"]
mod support;

// ARITH: test arithmetic on counts; an overflow panics the test.
#[allow(clippy::arithmetic_side_effects)]
#[cfg(target_os = "linux")]
mod run {
    use super::support;

    use oss_node::boot::{Node, NodeConfig, start};
    use oss_testkit::TempDir;

    const DOCS: usize = 3_000;

    fn boot(root: &str, id: &str, roles: &str, extra: &[(&str, String)]) -> Node {
        let lookup = |key: &str| match key {
            "OSS_NODE_ID" => Some(id.to_owned()),
            "OSS_ROLES" => Some(roles.to_owned()),
            "OSS_LEASE_TTL_MS" => Some("30000".to_owned()),
            "OSS_STORE" => Some("fs".to_owned()),
            "OSS_FS_ROOT" => Some(root.to_owned()),
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
            other => extra
                .iter()
                .find(|(k, _)| *k == other)
                .map(|(_, v)| v.clone()),
        };
        start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts")
    }

    fn fill(node: &Node) {
        let addr = node.addr();
        let put = support::request(
            addr,
            "PUT",
            "/docs",
            Some(br#"{"mappings":{"properties":{"body":{"type":"text"}}}}"#),
        );
        assert_eq!(put.status, 200, "{}", put.text());
        let mut body = String::new();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for i in 0..DOCS {
            body.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n"));
            let words: Vec<String> = (0..20).map(|_| format!("w{}", next() % 2_000)).collect();
            body.push_str(&format!("{{\"body\":\"{}\"}}\n", words.join(" ")));
        }
        let r = support::request(
            addr,
            "POST",
            "/docs/_bulk?refresh=true",
            Some(body.as_bytes()),
        );
        assert_eq!(r.status, 200, "{}", r.text());
    }

    fn await_ready(node: &Node) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let r = support::request(node.addr(), "GET", "/docs/_count", None);
            if r.status == 200 && r.text().contains(&format!("\"count\":{DOCS}")) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "{}", r.text());
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    fn searches(node: &Node) -> Vec<String> {
        (0..40)
            .map(|i| {
                let q = format!(
                    r#"{{"size":20,"query":{{"match":{{"body":"w{} w{}"}}}}}}"#,
                    i * 37 % 2_000,
                    i * 91 % 2_000
                );
                let r = support::request(node.addr(), "POST", "/docs/_search", Some(q.as_bytes()));
                assert_eq!(r.status, 200, "{}", r.text());
                r.text().split_once("\"hits\"").expect("hits").1.to_owned()
            })
            .collect()
    }

    // AC-3
    #[test]
    fn a_read_through_node_with_a_heap_bound_answers_as_a_demand_filled_one() {
        let dir = TempDir::new("page-cache-limits-node");
        let root = dir.path().join("store").display().to_string();
        let writer = boot(&root, "w1", "ingest", &[]);
        fill(&writer);

        let plain = boot(&root, "s1", "search", &[]);
        await_ready(&plain);
        let before = searches(&plain);
        drop(plain);

        let tier = dir.path().join("tier");
        let through = boot(
            &root,
            "s2",
            "search",
            &[
                ("OSS_PAGE_CACHE_DIR", tier.display().to_string()),
                ("OSS_PAGE_CACHE_BYTES", (256u64 << 20).to_string()),
                ("OSS_PAGE_CACHE_DEMAND_PAGING", "false".to_owned()),
                ("OSS_PAGE_CACHE_HEAP_BYTES", (256u64 << 20).to_string()),
                ("OSS_PAGE_CACHE_SPILL_BYTES", (256u64 << 20).to_string()),
            ],
        );
        await_ready(&through);
        assert_eq!(searches(&through), before, "every answer");
        let kept = std::fs::read_dir(&tier).expect("tier dir").count();
        assert!(kept > 0, "the tier holds what the searches read");
    }
}
