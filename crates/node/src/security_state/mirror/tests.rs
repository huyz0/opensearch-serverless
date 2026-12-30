//! Reading the security config mirror over the S3 emulator; compiled only under `#[cfg(test)]`.

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{Emulator, S3Op, SliceSource};
use oss_coordinator::security::Who;
use oss_format::mirror_body_key;
use serde_json::json;

use super::*;

const MINUTE: u64 = 60_000;

fn trust() -> MirrorTrust {
    MirrorTrust {
        base: "stock/".to_owned(),
        cluster_uuid: "c1".to_owned(),
        max_age_millis: 5 * MINUTE,
        max_body: 1 << 20,
    }
}

fn local() -> Local<'static> {
    Local {
        admin: ("admin", "$2y$12$x"),
        admin_roles: None,
    }
}

fn body() -> serde_json::Value {
    json!({
        "internalusers": {"ann": {"hash": "$2y$12$abc", "backend_roles": []}},
        "roles": {
            "reader": {"index_permissions": [{"index_patterns": ["logs-*"], "allowed_actions": ["read"]}]},
            "masked": {"index_permissions": [{"index_patterns": ["*"], "allowed_actions": ["read"], "masked_fields": ["ssn"]}]}
        },
        "rolesmapping": {
            "reader": {"users": ["ann", "bob"]},
            "masked": {"users": ["bob"]}
        },
        "config": {"config": {"dynamic": {"http": {"anonymous_auth_enabled": true}, "do_not_fail_on_forbidden": true}}}
    })
}

/// Writes `body` and a pointer naming it, checked at `checked_at`, for `cluster`.
fn publish(
    store: &Emulator,
    body: &serde_json::Value,
    cluster: &str,
    checked_at: u64,
    generation: u64,
) -> u64 {
    let bytes = body.to_string().into_bytes();
    let key = mirror_body_key(&bytes, &format!("n{checked_at}"));
    let mut buf = vec![0u8; 4096];
    store
        .create_if_absent(
            &format!("stock/security-mirror/body/{key}"),
            &mut SliceSource::new(&bytes),
            &mut buf,
        )
        .unwrap();
    let pointer = MirrorPointer {
        body: key,
        body_len: u64::try_from(bytes.len()).unwrap(),
        cluster_uuid: cluster.to_owned(),
        index_uuid: "i".to_owned(),
        state: (1, 1),
        docs: [None; 8],
        checked_at_millis: checked_at,
        heartbeat_seconds: 60,
        retired: Vec::new(),
    };
    match store
        .swap_register(
            "stock/security-mirror/pointer",
            generation,
            &pointer.encode().unwrap(),
        )
        .unwrap()
    {
        oss_blob::SwapOutcome::Applied(g) => g,
        other => panic!("{other:?}"),
    }
}

fn source() -> (Arc<Emulator>, MirrorSource) {
    let store = Arc::new(Emulator::new(1 << 24, 0));
    let budget = MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(Pool::RequestBodies, 32 << 20)
            .unwrap(),
    );
    let source = MirrorSource::new(store.clone(), budget);
    (store, source)
}

#[test]
fn a_mirrored_user_gets_mapped_roles_and_a_filtering_role_takes_all_roles() {
    // AC-36
    let (store, source) = source();
    let wall = 100 * MINUTE;
    publish(&store, &body(), "c1", wall, ABSENT_GENERATION);
    let config = source.config(&trust(), &local(), (wall, 0)).unwrap();
    assert!(config.user("ann").is_some());
    assert_eq!(
        config.roles_of(Who::stored("ann")),
        vec!["reader".to_owned()]
    );
    // bob holds the masking role too: no role at all, never reader's
    // unmasked read.
    assert!(config.roles_of(Who::stored("bob")).is_empty());
    assert!(!config.stored().flag("do_not_fail_on_forbidden", true));
    let stored = config.stored().to_stored().unwrap();
    assert!(
        stored.contains(r#""anonymous_auth_enabled":false"#),
        "{stored}"
    );
}

#[test]
fn an_old_read_another_cluster_or_no_pin_refuses() {
    // AC-36
    let (store, source) = source();
    let wall = 100 * MINUTE;
    let g = publish(&store, &body(), "c1", wall - 6 * MINUTE, ABSENT_GENERATION);
    assert_eq!(
        source.config(&trust(), &local(), (wall, 0)).unwrap_err(),
        Refusal::Expired
    );
    let g = publish(&store, &body(), "c1", wall, g);
    let config = source.config(&trust(), &local(), (wall, 0));
    assert!(config.is_ok());
    // Served within the read interval; past max age plus skew, refused
    // even though the store still names it.
    assert!(source.config(&trust(), &local(), (wall, 1000)).is_ok());
    let past = 5 * MINUTE + SKEW_MILLIS;
    assert_eq!(
        source
            .config(&trust(), &local(), (wall + past, past))
            .unwrap_err(),
        Refusal::Expired
    );
    publish(&store, &body(), "c2", wall + past, g);
    assert_eq!(
        source
            .config(&trust(), &local(), (wall + past, past))
            .unwrap_err(),
        Refusal::OtherCluster("c2".to_owned())
    );
    let unpinned = MirrorTrust {
        cluster_uuid: String::new(),
        ..trust()
    };
    assert_eq!(
        source
            .config(&unpinned, &local(), (wall + past, past))
            .unwrap_err(),
        Refusal::NotPinned("c2".to_owned())
    );
}

#[test]
fn a_checked_at_ahead_of_this_clock_counts_as_now() {
    // AC-36
    let (store, source) = source();
    let wall = 100 * MINUTE;
    publish(&store, &body(), "c1", wall + 60 * MINUTE, ABSENT_GENERATION);
    assert!(source.config(&trust(), &local(), (wall, 0)).is_ok());
    let past = 5 * MINUTE + SKEW_MILLIS;
    assert_eq!(
        source
            .config(&trust(), &local(), (wall + past, past))
            .unwrap_err(),
        Refusal::Expired
    );
}

#[test]
fn an_unreadable_store_serves_the_last_read_until_it_expires() {
    // AC-36
    let (store, source) = source();
    let wall = 100 * MINUTE;
    publish(&store, &body(), "c1", wall, ABSENT_GENERATION);
    assert!(source.config(&trust(), &local(), (wall, 0)).is_ok());
    store.fail_next(S3Op::Get, 64);
    // The read itself fails; the last read serves.
    assert!(matches!(
        source.read(&trust(), &local(), (wall + MINUTE, MINUTE)),
        Err(Refusal::Unreadable(_))
    ));
    assert!(
        source
            .config(&trust(), &local(), (wall + MINUTE, MINUTE))
            .is_ok()
    );
    let past = 5 * MINUTE + SKEW_MILLIS;
    assert!(
        source
            .config(&trust(), &local(), (wall + past, past))
            .is_err()
    );
}

#[test]
fn a_body_over_the_cap_an_allowlist_or_the_admin_name_refuses() {
    // AC-36
    let (store, source) = source();
    let wall = 100 * MINUTE;
    let g = publish(&store, &body(), "c1", wall, ABSENT_GENERATION);
    let small = MirrorTrust {
        max_body: 16,
        ..trust()
    };
    assert!(matches!(
        source.config(&small, &local(), (wall, 0)).unwrap_err(),
        Refusal::TooLarge(_)
    ));
    let mut allow = body();
    allow["allowlist"] = json!({"config": {"enabled": true}});
    let g = publish(&store, &allow, "c1", wall + 1, g);
    assert_eq!(
        source
            .config(&trust(), &local(), (wall + 1, 0))
            .unwrap_err(),
        Refusal::Allowlist
    );
    let mut admin = body();
    admin["internalusers"]["admin"] = json!({"hash": "$2y$12$other"});
    publish(&store, &admin, "c1", wall + 2, g);
    assert_eq!(
        source
            .config(&trust(), &local(), (wall + 2, 0))
            .unwrap_err(),
        Refusal::AdminShadowed
    );
}

#[test]
fn no_base_or_no_pointer_refuses() {
    // AC-36
    let (_store, source) = source();
    let none = MirrorTrust {
        base: String::new(),
        ..trust()
    };
    assert_eq!(
        source.config(&none, &local(), (1, 0)).unwrap_err(),
        Refusal::NoBase
    );
    assert_eq!(
        source.config(&trust(), &local(), (1, 0)).unwrap_err(),
        Refusal::NoPointer
    );
}
