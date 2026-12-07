//! docs/specs/ism-alias-targets: an alias names its member indices in the
//! attach, detach, change and explain routes, and a pattern stays refused.

use crate::ism_rig::{ADD, BUF, POLICY, Rig, call, json, rig, seed};

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::AliasRecord;
use oss_meta::{DeleteMode, DescriptorStore};

fn alias(r: &Rig, name: &str, members: &[&str]) {
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let descriptors =
        DescriptorStore::new(blobs, "", DeleteMode::Conditional).expect("descriptors");
    descriptors
        .create_alias(&AliasRecord::new(name, members), 1, &mut vec![0u8; BUF])
        .expect("alias");
}

// AC-1
#[test]
fn an_alias_target_manages_each_member_once_and_a_pattern_is_refused() {
    let r = rig();
    for (i, name) in ["logs-1", "logs-2", "other"].iter().enumerate() {
        seed(&r, name, i64::try_from(i).expect("small"));
    }
    alias(&r, "logs", &["logs-1", "logs-2"]);
    assert_eq!(
        call(&r, "PUT", "/_plugins/_ism/policies/logs", Some(POLICY)).status,
        201
    );
    let added = call(&r, "POST", "/_plugins/_ism/add/logs,logs-1", Some(ADD));
    assert_eq!(added.status, 200, "{}", added.text());
    assert_eq!(json(&added)["updated_indices"], 2, "{}", added.text());
    let explained = json(&call(&r, "GET", "/_plugins/_ism/explain/logs", None));
    assert_eq!(explained["total_managed_indices"], 2, "{explained}");
    let refused = call(&r, "POST", "/_plugins/_ism/add/logs-*", Some(ADD));
    assert_eq!(refused.status, 400, "{}", refused.text());
    let removed = json(&call(&r, "POST", "/_plugins/_ism/remove/logs", None));
    assert_eq!(removed["updated_indices"], 2, "{removed}");
}
