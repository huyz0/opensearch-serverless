//! docs/specs/security-directory/SPEC.md, slice 2: internal users past 1000
//! names, through the management routes and the node's security state.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::BlobStore;
use oss_coordinator::security::LookupError;
use oss_format::DocKind;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::DocSet;
use oss_node::security_state::{Clock, SecurityState};

use crate::security_route::{API, BUF, call, rig};

const USER: &str = r#"{"hash":"$2b$04$abcdefghijklmnopqrstuuabcdefghijklmnopqrstuvwxyz01234","backend_roles":["b"]}"#;

/// A rig whose users set holds exactly 1000 names, written straight to it.
fn full() -> crate::security_route::Rig {
    let r = rig();
    let set = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::SecurityInternalUsers,
    )
    .expect("set");
    let mut marker = vec![0u8; BUF];
    for i in 0..1000 {
        set.put(&format!("user-{i}"), USER.as_bytes(), false, &mut marker)
            .expect("seeds");
    }
    r
}

#[test]
fn the_1001st_user_moves_the_set_and_every_route_still_answers() {
    let r = full();
    let put = call(
        &r,
        "PUT",
        &format!("{API}/internalusers/user-1000"),
        Some(r#"{"password":"Zz9!longEnough","backend_roles":["c"]}"#),
    );
    assert_eq!(put.0, 201, "{}", put.1);
    let old = call(&r, "GET", &format!("{API}/internalusers/user-5"), None);
    assert_eq!(old.0, 200, "{}", old.1);
    let new = call(&r, "GET", &format!("{API}/internalusers/user-1000"), None);
    assert_eq!(new.0, 200, "{}", new.1);
    assert!(!new.1.contains("$2"), "{}", new.1);
    let ghost = call(&r, "GET", &format!("{API}/internalusers/nobody"), None);
    assert_eq!(ghost.0, 404, "{}", ghost.1);
    // An update and a delete go to the shards.
    let again = call(
        &r,
        "PUT",
        &format!("{API}/internalusers/user-5"),
        Some(r#"{"backend_roles":["z"]}"#),
    );
    assert_eq!(again.0, 200, "{}", again.1);
    assert!(
        call(&r, "GET", &format!("{API}/internalusers/user-5"), None)
            .1
            .contains("\"z\"")
    );
    let gone = call(&r, "DELETE", &format!("{API}/internalusers/user-6"), None);
    assert_eq!(gone.0, 200, "{}", gone.1);
    assert_eq!(
        call(&r, "GET", &format!("{API}/internalusers/user-6"), None).0,
        404
    );
}

#[test]
fn a_moved_list_needs_a_page_and_pages_cover_every_user_once() {
    let r = full();
    call(
        &r,
        "PUT",
        &format!("{API}/internalusers/user-1000"),
        Some(r#"{"password":"Zz9!longEnough"}"#),
    );
    let unpaged = call(&r, "GET", &format!("{API}/internalusers"), None);
    assert_eq!(unpaged.0, 400, "{}", unpaged.1);
    assert!(unpaged.1.contains("size"), "{}", unpaged.1);
    let too_big = call(&r, "GET", &format!("{API}/internalusers?size=1001"), None);
    assert_eq!(too_big.0, 400, "{}", too_big.1);
    let mut seen = std::collections::BTreeSet::new();
    let mut from = 0u64;
    loop {
        let page = call(
            &r,
            "GET",
            &format!("{API}/internalusers?size=300&from={from}"),
            None,
        );
        assert_eq!(page.0, 200, "{}", page.1);
        let json: serde_json::Value = serde_json::from_str(&page.1).expect("json");
        let object = json.as_object().expect("object");
        for name in object.keys().filter(|k| !k.starts_with('_')) {
            assert!(seen.insert(name.clone()), "{name} twice");
        }
        match object.get("_next_from").and_then(serde_json::Value::as_u64) {
            Some(next) => from = next,
            None => break,
        }
    }
    let shipped = seen.iter().filter(|n| !n.starts_with("user-")).count();
    assert_eq!(seen.len() - shipped, 1001, "{shipped} shipped users");
}

#[test]
fn the_node_looks_a_moved_users_up_by_name_and_bounds_cold_lookups() {
    let r = full();
    call(
        &r,
        "PUT",
        &format!("{API}/internalusers/user-1000"),
        Some(r#"{"password":"Zz9!longEnough","backend_roles":["c"]}"#),
    );
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock: Clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("fits"),
    );
    let state = SecurityState::new(
        &blobs,
        "",
        BUF,
        10_000,
        (
            "admin".to_owned(),
            bcrypt::hash("Adm1n!Password", 4).expect("hash"),
        ),
        &budget,
        Arc::clone(&clock),
    )
    .expect("state");
    let config = state.config().expect("config");
    let found = config.user_checked("user-1000").expect("looked up");
    assert_eq!(found.expect("is there").backend_roles, ["c"]);
    assert!(config.user_checked("user-7").expect("looked up").is_some());
    assert!(config.user_checked("nobody").expect("looked up").is_none());
    assert_eq!(config.roles_of("nobody"), Vec::<String>::new());
    // Unknown names are throttled to the node's budget, whatever is asked.
    let refused = (0..200)
        .filter(|i| {
            matches!(
                config.user_checked(&format!("stranger-{i}")),
                Err(LookupError::Throttled)
            )
        })
        .count();
    assert!(
        refused >= 100,
        "only {refused} of 200 cold names were refused"
    );
    // A name that can never be stored is absent, not an outage.
    now.fetch_add(60_000, Ordering::SeqCst);
    for odd in ["DOMAIN\\user", "a,b", "_x"] {
        assert!(config.user_checked(odd).expect("absent").is_none(), "{odd}");
    }
    // A cached name still answers when the budget is spent.
    assert!(config.user_checked("user-1000").expect("cached").is_some());
}

/// A rig whose tenants set holds exactly 1000 names.
fn full_tenants() -> crate::security_route::Rig {
    let r = rig();
    let set = DocSet::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DocKind::SecurityTenants,
    )
    .expect("set");
    let mut marker = vec![0u8; BUF];
    for i in 0..1000 {
        set.put(
            &format!("tenant-{i}"),
            br#"{"description":"d"}"#,
            false,
            &mut marker,
        )
        .expect("seeds");
    }
    r
}

#[test]
fn the_1001st_tenant_moves_the_set_and_lists_by_page() {
    let r = full_tenants();
    let put = call(
        &r,
        "PUT",
        &format!("{API}/tenants/tenant-1000"),
        Some(r#"{"description":"new"}"#),
    );
    assert_eq!(put.0, 201, "{}", put.1);
    for name in ["tenant-1", "tenant-1000"] {
        let read = call(&r, "GET", &format!("{API}/tenants/{name}"), None);
        assert_eq!(read.0, 200, "{}", read.1);
    }
    assert_eq!(call(&r, "GET", &format!("{API}/tenants"), None).0, 400);
    let mut count = 0;
    let mut from = 0u64;
    loop {
        let page = call(
            &r,
            "GET",
            &format!("{API}/tenants?size=500&from={from}"),
            None,
        );
        assert_eq!(page.0, 200, "{}", page.1);
        let json: serde_json::Value = serde_json::from_str(&page.1).expect("json");
        let object = json.as_object().expect("object");
        count += object.keys().filter(|k| k.starts_with("tenant-")).count();
        match object.get("_next_from").and_then(serde_json::Value::as_u64) {
            Some(next) => from = next,
            None => break,
        }
    }
    assert_eq!(count, 1001);
}

#[test]
fn a_requested_tenant_is_checked_by_name_in_a_moved_set() {
    let r = full_tenants();
    call(
        &r,
        "PUT",
        &format!("{API}/tenants/tenant-1000"),
        Some(r#"{"description":"n"}"#),
    );
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock: Clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let budget = MemoryBudget::new(
        &BudgetConfig::new(128 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("fits"),
    );
    let state = SecurityState::new(
        &blobs,
        "",
        BUF,
        10_000,
        (
            "admin".to_owned(),
            bcrypt::hash("Adm1n!Password", 4).expect("hash"),
        ),
        &budget,
        clock,
    )
    .expect("state");
    let config = state.config().expect("config");
    assert_eq!(config.tenant_held("admin", "tenant-1000"), Ok(Some(true)));
    assert_eq!(config.tenant_held("admin", "tenant-7"), Ok(Some(true)));
    assert_eq!(config.tenant_held("admin", "no-such-tenant"), Ok(None));
    assert_eq!(config.tenant_held("admin", "global_tenant"), Ok(Some(true)));
    // Someone with no role granting it holds nothing, and their own private tenant is theirs.
    assert_eq!(config.tenant_held("carol", "tenant-7"), Ok(None));
    assert_eq!(config.tenant_held("carol", "carol"), Ok(Some(true)));
}
