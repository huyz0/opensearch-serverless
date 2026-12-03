//! docs/specs/manifest-docs AC-3: the manifest a node's writer publishes
//! carries the live documents of its commit.

use super::writer_open_logged::register;
use super::writer_takeover::{cluster, create, node_logging, write};

// AC-3
#[test]
fn a_published_commit_carries_its_live_document_count() {
    let c = cluster();
    create(&c, "logs", "u1");
    let node = node_logging(&c, "node-1", 1, false, None, None, (false, false, None));
    write(&node.role, "a");
    write(&node.role, "b");
    node.role.publish_due();
    assert_eq!(register(&c).docs, 2);
    write(&node.role, "a");
    write(&node.role, "c");
    node.role.publish_due();
    assert_eq!(register(&c).docs, 3, "a replaced, c new");
}
