use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;

struct View(Vec<NodeLease>);

impl Leases for View {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.clone().into()
    }
}

/// A lease of 60 s stamped to run out at 100 s: its margin is 1,875 ms.
fn lease(node: &str, ephemeral: &str) -> NodeLease {
    let mut l = NodeLease::new(node, ephemeral, "127.0.0.1:9300", 100_000);
    l.lifetime_millis = Some(60_000);
    l
}

#[test]
fn a_lease_lapses_only_past_its_expiry_and_the_skew_margin() {
    let l = lease("n1", "e1");
    assert!(
        !lapsed(&l, 100_000),
        "at its expiry a takeover may only begin"
    );
    assert!(!lapsed(&l, 101_875), "within the margin");
    assert!(lapsed(&l, 101_876));
    let mut older = l.clone();
    older.lifetime_millis = None;
    assert!(!lapsed(&older, 10_000_000), "no lifetime: never judged");
    let mut endless = l;
    endless.expires_at_millis = 0;
    assert!(!lapsed(&endless, 10_000_000), "no expiry: never judged");
}

#[test]
fn the_owner_is_gone_when_revoked_replaced_lapsed_or_absent() {
    let owner = lease("n1", "e1");
    let other = lease("n2", "e9");
    let live = View(vec![other.clone(), owner.clone()]);
    assert!(!gone_from(&live, &owner, 100_000));
    assert!(gone_from(&live, &owner, 101_876), "lapsed");
    let mut revoked = owner.clone();
    revoked.revoked = true;
    assert!(gone_from(&View(vec![revoked]), &owner, 0));
    assert!(
        gone_from(&View(vec![lease("n1", "e2")]), &owner, 0),
        "another process"
    );
    assert!(gone_from(&View(vec![other]), &owner, 0), "absent");
}

#[test]
fn the_switch_is_on_by_default_dynamic_and_followed() {
    assert!(GIVE_UP_ON_LEASE_LOSS.setting().dynamic);
    assert!(GIVE_UP_ON_LEASE_LOSS.default());
    let off: BTreeMap<String, String> =
        [(GIVE_UP_ON_LEASE_LOSS.key().to_owned(), "false".to_owned())].into();
    let v = GIVE_UP_ON_LEASE_LOSS.get(&off).expect("a value");
    assert!(!v);
}

#[test]
fn the_register_turns_the_switch_off_and_on_again() {
    let named = |v: &str| -> BTreeMap<String, String> {
        [(GIVE_UP_ON_LEASE_LOSS.key().to_owned(), v.to_owned())].into()
    };
    apply(&named("false"));
    assert!(!on());
    apply(&named("not a bool"));
    assert!(on(), "a value it refuses means the default");
    apply(&named("false"));
    apply(&BTreeMap::<String, String>::new());
    assert!(on(), "removed means the default");
}
