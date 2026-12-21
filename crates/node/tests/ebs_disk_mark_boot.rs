//! docs/specs/ebs-disk-mark AC-3 and AC-5: a booted node with a local-copy
//! directory answers not ready while its disk mark is gone, and ready again
//! once it reads back; a node without one is not watched.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;

use oss_node::boot::{Node, start};
use oss_node::lifecycle::disk_mark;
use oss_testkit::TempDir;

fn node(root: &Path, copies: Option<&Path>) -> Node {
    let root = root.display().to_string();
    let copies = copies.map(|c| c.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => return copies.clone(),
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                _ => return None,
            }
            .to_owned(),
        )
    };
    start(&seed::node_config(lookup)).expect("starts")
}

#[test]
fn a_node_whose_disk_mark_is_gone_answers_not_ready_until_it_reads_back() {
    let dir = TempDir::new("disk-mark-boot");
    let copies = dir.path().join("copies");
    let node = node(&dir.path().join("root"), Some(&copies));
    let ready = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(ready.status, 200, "{}", ready.text());

    let mark = copies.join(disk_mark::FILE);
    let id = std::fs::read_to_string(&mark).expect("the start marked its disk");
    std::fs::remove_file(&mark).expect("removes");
    let lost = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(lost.status, 503);
    assert_eq!(lost.text(), r#"{"ready":false,"state":"disk_lost"}"#);

    std::fs::write(&mark, &id).expect("writes");
    let back = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(back.status, 200, "{}", back.text());

    std::fs::remove_dir_all(&copies).expect("the whole disk goes");
    let gone = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(gone.status, 503, "{}", gone.text());
    std::fs::create_dir_all(&copies).expect("recreated empty");
    let empty = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(empty.status, 503, "an empty directory is another disk");
    std::fs::write(&mark, id).expect("writes");
    let back = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(back.status, 200, "{}", back.text());
}

#[test]
fn a_node_without_local_copies_marks_nothing_and_stays_ready() {
    let dir = TempDir::new("disk-mark-none");
    let node = node(&dir.path().join("root"), None);
    let ready = support::request(node.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(ready.status, 200, "{}", ready.text());
    assert!(!dir.path().join("copies").exists());
}
