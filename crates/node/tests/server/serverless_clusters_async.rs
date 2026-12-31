//! docs/specs/serverless-clusters, asynchronous search: an id carries the
//! cluster that runs its job, so a get or delete through any cluster's node
//! reaches it.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

const ROOT: &str = "/_plugins/_asynchronous_search";

fn expect(reply: (u16, String), status: u16) -> String {
    assert_eq!(reply.0, status, "{}", reply.1);
    reply.1
}

fn id_of(text: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(text).expect("json");
    v["id"].as_str().expect("an id").to_owned()
}

// AC-22
#[test]
fn an_async_search_id_is_served_by_the_cluster_that_runs_it() {
    let (dir_a, dir_b) = (TempDir::new("async-a"), TempDir::new("async-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    for index in ["tenant-42_x", "globex_x"] {
        let path = format!("/{index}/_doc/1?refresh=true");
        expect(send(&a, "PUT", &path, Some(r#"{"n":1}"#)), 201);
    }
    let submit = |index: &str| {
        format!("/{index}{ROOT}?wait_for_completion_timeout=1s&keep_on_completion=true")
    };
    let body = Some(r#"{"query":{"match_all":{}}}"#);
    // A job of the other cluster's index runs there, its id tagged so.
    let there = id_of(&expect(send(&a, "POST", &submit("globex_x"), body), 200));
    assert!(there.ends_with(".b"), "{there}");
    let text = expect(send(&a, "GET", &format!("{ROOT}/{there}"), None), 200);
    assert_eq!(id_of(&text), there);
    // One of this cluster's runs here, and is reached through the other.
    let here = id_of(&expect(send(&a, "POST", &submit("tenant-42_x"), body), 200));
    assert!(here.ends_with(".a"), "{here}");
    let text = expect(send(&b, "GET", &format!("{ROOT}/{here}"), None), 200);
    assert_eq!(id_of(&text), here);
    // Without its tag, or with a tag no cluster has, an id is no job.
    let (own, _) = there.rsplit_once('.').expect("tagged");
    expect(send(&a, "GET", &format!("{ROOT}/{own}"), None), 404);
    expect(send(&a, "GET", &format!("{ROOT}/{own}.zz"), None), 404);
    // A delete reaches it too.
    expect(send(&a, "DELETE", &format!("{ROOT}/{there}"), None), 200);
    expect(send(&b, "GET", &format!("{ROOT}/{there}"), None), 404);
}
