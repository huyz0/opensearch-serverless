//! docs/specs/serverless-clusters, restores: a restore or clone that would
//! make an index or alias another serverless cluster holds is refused before
//! anything is read or written.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

const ELSEWHERE: &str = "the request names indices that another serverless cluster holds";

/// A node on `root` whose takes record aliases.
fn boot_capturing(root: &std::path::Path, id: &str) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_SNAPSHOTS_TAKE_CAPTURE_ALIASES" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn expect(reply: (u16, String), status: u16) -> String {
    assert_eq!(reply.0, status, "{}", reply.1);
    reply.1
}

fn refused(reply: (u16, String)) {
    let text = expect(reply, 400);
    assert!(text.contains(ELSEWHERE), "{text}");
    assert!(
        text.contains("restored only into this cluster's names"),
        "{text}"
    );
}

// AC-19
#[test]
fn a_restore_making_another_clusters_names_is_refused() {
    let (dir_a, dir_b) = (TempDir::new("restore-a"), TempDir::new("restore-b"));
    let (a, b) = (boot_capturing(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    // Made before the map is set: an alias another cluster will hold.
    expect(send(&a, "PUT", "/tenant-42_x", Some("{}")), 200);
    let doc = Some(r#"{"n":1}"#);
    expect(
        send(&a, "PUT", "/tenant-42_x/_doc/1?refresh=true", doc),
        201,
    );
    expect(send(&a, "PUT", "/tenant-42_x/_alias/globex_all", None), 200);
    let repo =
        r#"{"type":"fs","settings":{"location":"x","remote_store_index_shallow_copy":true}}"#;
    expect(send(&a, "PUT", "/_snapshot/backups", Some(repo)), 200);
    let take = Some(r#"{"indices":"tenant-42_x"}"#);
    let path = "/_snapshot/backups/daily?wait_for_completion=true";
    expect(send(&a, "PUT", path, take), 200);
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    let restore = "/_snapshot/backups/daily/_restore?wait_for_completion=true";
    let renamed = |to: &str, aliases: bool| {
        format!(
            r#"{{"rename_pattern":"tenant-42_x","rename_replacement":"{to}","include_aliases":{aliases}}}"#
        )
    };
    // Settings the restore refuses later (501) show the target is placed
    // first, before any entry is read or anything is created.
    let ebs = r#"{"rename_pattern":"tenant-42_x","rename_replacement":"globex_x","include_aliases":false,"index_settings":{"index.serverless.storage.mode":"ebs"}}"#;
    refused(send(&a, "POST", restore, Some(ebs)));
    // A target another cluster holds is refused.
    refused(send(&a, "POST", restore, Some(&renamed("globex_x", false))));
    // So is a restored alias another cluster holds.
    refused(send(
        &a,
        "POST",
        restore,
        Some(&renamed("tenant-42_y", true)),
    ));
    expect(send(&a, "GET", "/tenant-42_y", None), 404);
    // Without it the same restore is made here.
    expect(
        send(&a, "POST", restore, Some(&renamed("tenant-42_y", false))),
        200,
    );
    expect(send(&a, "GET", "/tenant-42_y/_doc/1", None), 200);
    // A clone into another cluster's name is refused too; one into this
    // cluster's name goes on to its own checks.
    let (status, text) = send(
        &a,
        "POST",
        "/tenant-42_x/_clone/tenant-42_c?max_copy_bytes=16777216",
        None,
    );
    assert_eq!(status, 409, "{text}");
    refused(send(
        &a,
        "POST",
        "/tenant-42_x/_clone/globex_c?max_copy_bytes=16777216",
        None,
    ));
}
