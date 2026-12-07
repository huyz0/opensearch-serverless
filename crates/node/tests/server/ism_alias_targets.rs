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

// docs/specs/ism-explain-all AC-1
#[test]
fn an_index_less_explain_lists_the_managed_indices_a_page_at_a_time() {
    let r = rig();
    for (i, name) in ["a-1", "a-2", "a-3", "plain"].iter().enumerate() {
        seed(&r, name, i64::try_from(i).expect("small"));
    }
    assert_eq!(
        call(&r, "PUT", "/_plugins/_ism/policies/logs", Some(POLICY)).status,
        201
    );
    let added = call(&r, "POST", "/_plugins/_ism/add/a-1,a-2,a-3", Some(ADD));
    assert_eq!(added.status, 200, "{}", added.text());
    let all = json(&call(&r, "GET", "/_plugins/_ism/explain", None));
    assert_eq!(all["total_managed_indices"], 3, "{all}");
    assert_eq!(all["a-2"]["policy_id"], "logs");
    assert!(all.get("plain").is_none());
    let page = json(&call(
        &r,
        "POST",
        "/_plugins/_ism/explain?size=1&from=1",
        None,
    ));
    assert_eq!(page["total_managed_indices"], 3, "{page}");
    assert!(
        page.get("a-2").is_some() && page.get("a-1").is_none(),
        "{page}"
    );
    let desc = json(&call(
        &r,
        "GET",
        "/_plugins/_ism/explain?size=1&sortOrder=desc",
        None,
    ));
    assert!(desc.get("a-3").is_some(), "{desc}");
    let refused = call(&r, "GET", "/_plugins/_ism/explain?queryString=a", None);
    assert_eq!(refused.status, 400, "{}", refused.text());
}
