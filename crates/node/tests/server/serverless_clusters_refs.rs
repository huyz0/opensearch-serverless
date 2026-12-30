//! docs/specs/serverless-clusters, references: a request that names
//! another serverless cluster's index inside its body or query.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

const ELSEWHERE: &str = "the request names indices that another serverless cluster holds";

// AC-18
#[test]
fn a_query_reading_another_clusters_index_is_refused() {
    let (dir_a, dir_b) = (TempDir::new("refs-a"), TempDir::new("refs-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    let docs = "{\"index\":{\"_id\":\"1\"}}\n{\"n\":1,\"q\":{\"term\":{\"n\":1}}}\n";
    for index in ["tenant-42_x", "tenant-42_y", "globex_x"] {
        let mapping =
            r#"{"mappings":{"properties":{"n":{"type":"long"},"q":{"type":"percolator"}}}}"#;
        let (status, text) = send(&a, "PUT", &format!("/{index}"), Some(mapping));
        assert_eq!(status, 200, "{text}");
        let (status, text) = send(
            &a,
            "POST",
            &format!("/{index}/_bulk?refresh=true"),
            Some(docs),
        );
        assert_eq!(status, 200, "{text}");
    }
    let lookup = |index: &str| {
        format!(r#"{{"query":{{"terms":{{"n":{{"index":"{index}","id":"1","path":"n"}}}}}}}}"#)
    };
    // A lookup in this cluster's index reads it.
    let (status, text) = send(
        &a,
        "POST",
        "/tenant-42_x/_search",
        Some(&lookup("tenant-42_y")),
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""_id":"1""#), "{text}");
    // One in another cluster's index is refused, not read as empty here.
    let (status, text) = send(
        &a,
        "POST",
        "/tenant-42_x/_search",
        Some(&lookup("globex_x")),
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains(ELSEWHERE), "{text}");
    // As is a count, a validate, and a percolate of another cluster's
    // document.
    for path in ["/tenant-42_x/_count", "/tenant-42_x/_validate/query"] {
        let (status, text) = send(&a, "POST", path, Some(&lookup("globex_x")));
        assert_eq!(status, 400, "{path}: {text}");
        assert!(text.contains(ELSEWHERE), "{path}: {text}");
    }
    // A pattern is no one index: not placed, failing as the read fails.
    let (status, text) = send(
        &a,
        "POST",
        "/tenant-42_x/_search",
        Some(&lookup("globex_*")),
    );
    assert!(!text.contains(ELSEWHERE), "{status} {text}");
    let percolate = |index: &str| {
        format!(r#"{{"query":{{"percolate":{{"field":"q","index":"{index}","id":"1"}}}}}}"#)
    };
    let (status, text) = send(
        &a,
        "POST",
        "/tenant-42_x/_search",
        Some(&percolate("tenant-42_y")),
    );
    assert_eq!(status, 200, "{text}");
    // The stored query matches only the document as read: n is 1.
    assert!(text.contains(r#""_id":"1""#), "{text}");
    let (status, text) = send(
        &a,
        "POST",
        "/tenant-42_x/_search",
        Some(&percolate("globex_x")),
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains(ELSEWHERE), "{text}");
    // A search sent on to its owner refuses a lookup back into this cluster
    // there.
    let (status, text) = send(
        &a,
        "POST",
        "/globex_x/_search",
        Some(&lookup("tenant-42_y")),
    );
    assert_eq!(status, 400, "{text}");
    assert!(text.contains(ELSEWHERE), "{text}");
}
