//! A get by id of an index that sets `index.blocks.read`.

use super::{call, json_of, put, rig};

// docs/specs/index-close-open AC-5: an index whose settings set `index.blocks.read` is not read by id.
#[test]
fn a_get_or_multi_get_of_a_read_blocked_index_is_forbidden_per_document() {
    let r = rig();
    let one = call(&r, "GET", "/shut/_doc/a", None);
    assert_eq!(one.status, 403, "{}", one.text());
    assert_eq!(json_of(&one)["error"]["type"], "cluster_block_exception");
    assert!(
        one.text()
            .contains("index [shut] blocked by: [FORBIDDEN/7/index read (api)];"),
        "{}",
        one.text()
    );
    put(&r, "/docs/_doc/a", r#"{"n":1}"#);
    let body = r#"{"docs":[{"_index":"shut","_id":"a"},{"_index":"docs","_id":"a"}]}"#;
    let many = call(&r, "POST", "/_mget", Some(body));
    assert_eq!(many.status, 200, "{}", many.text());
    let docs = json_of(&many)["docs"].clone();
    assert_eq!(
        docs[0]["error"]["type"], "cluster_block_exception",
        "{docs}"
    );
    assert_eq!(docs[1]["found"], true, "{docs}");
}
