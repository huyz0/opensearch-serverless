//! The SAML domain follows its settings: built when they change, kept while a rebuilt one
//! waits for metadata, kept when new settings make no domain, and gone when they are removed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::security_saml::test_idp::{IDP, Idp, SP};
use crate::security_saml::token::derive_key;
use crate::security_setting::saml::{
    FORCE_AUTHN, IDP_ENTITY_ID, KIBANA_URL, METADATA_CONTENT, METADATA_PRIVATE, METADATA_URL,
    ROLES_KEY, SP_ENTITY_ID,
};

const KEY: &str = "dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA";

fn boot() -> SamlBoot {
    SamlBoot {
        key: Some(derive_key(KEY).unwrap()),
        file: None,
    }
}

fn pairs(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = [
        (IDP_ENTITY_ID, IDP),
        (SP_ENTITY_ID, SP),
        (KIBANA_URL, "https://dash.example.com"),
    ]
    .iter()
    .chain(extra)
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect();
    all.sort();
    all
}

/// A slot whose URL fetches answer `body`, and which records the private switch it was given.
fn slot(body: Arc<Mutex<Result<Vec<u8>, String>>>, private: Arc<AtomicBool>) -> Arc<SamlSlot> {
    SamlSlot::new(
        boot(),
        Arc::new(move |p| {
            private.store(p, Ordering::SeqCst);
            let body = Arc::clone(&body);
            Arc::new(move |_| body.lock().unwrap().clone())
        }),
        Arc::new(|| 1_796_637_660),
    )
}

fn wait_for(what: impl Fn() -> bool) -> bool {
    for _ in 0..500 {
        if what() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

// docs/specs/security-parity AC-59
#[test]
fn no_settings_is_no_domain_and_inline_metadata_is_one_at_once() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let s = slot(Arc::new(Mutex::new(Err("down".into()))), Arc::default());
    s.sync(&[]);
    assert!(s.current().is_none());
    assert_eq!(s.error(), None);
    s.sync(&pairs(&[(METADATA_CONTENT, &md)]));
    assert!(s.current().is_some_and(|d| d.challenge().is_some()));
    let first = s.current().unwrap();
    s.sync(&pairs(&[(METADATA_CONTENT, &md)]));
    assert!(
        Arc::ptr_eq(&first, &s.current().unwrap()),
        "unchanged settings build nothing"
    );
    s.sync(&[]);
    assert!(s.current().is_none(), "removing the settings turns it off");
}

// docs/specs/security-parity AC-59
#[test]
fn a_rebuilt_domain_for_the_same_idp_waits_for_its_metadata() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let body = Arc::new(Mutex::new(Ok(md.clone().into_bytes())));
    let private = Arc::new(AtomicBool::new(false));
    let s = slot(Arc::clone(&body), Arc::clone(&private));
    let url = [
        (METADATA_URL, "https://idp.example.com/md"),
        (METADATA_PRIVATE, "true"),
    ];
    s.sync(&pairs(&url));
    assert!(
        private.load(Ordering::SeqCst),
        "the switch reaches the fetch"
    );
    let old = s.current().unwrap();
    assert!(wait_for(|| old.live().current().is_some()));
    *body.lock().unwrap() = Err("down".to_owned());
    let mut more = url.to_vec();
    more.push((FORCE_AUTHN, "true"));
    s.sync(&pairs(&more));
    assert!(
        Arc::ptr_eq(&old, &s.current().unwrap()),
        "the old domain serves while the new one has no metadata"
    );
    assert!(wait_for(|| s.error().is_some_and(|e| e.contains("down"))));
    *body.lock().unwrap() = Ok(md.into_bytes());
    // The new domain's task retries every 30 s while it holds nothing; refresh it now.
    let pending = s.state.read().unwrap().pending.clone().unwrap();
    pending.live().refresh().unwrap();
    let new = s.current().unwrap();
    assert!(Arc::ptr_eq(&pending, &new));
    assert!(s.state.read().unwrap().pending.is_none());
    assert_eq!(s.error(), None);
}

// docs/specs/security-parity AC-59
#[test]
fn another_idp_replaces_the_domain_at_once() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let s = slot(Arc::new(Mutex::new(Err("down".into()))), Arc::default());
    s.sync(&pairs(&[(METADATA_CONTENT, &md)]));
    let old = s.current().unwrap();
    s.sync(&pairs(&[(METADATA_URL, "https://idp.example.com/md")]));
    let new = s.current().unwrap();
    assert!(!Arc::ptr_eq(&old, &new), "never the replaced IdP");
    assert_eq!(new.challenge(), None, "no metadata yet: SAML logins wait");
}

// docs/specs/security-parity AC-59
#[test]
fn settings_that_make_no_domain_turn_saml_off_and_say_why() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let s = slot(Arc::new(Mutex::new(Err("down".into()))), Arc::default());
    s.sync(&pairs(&[(METADATA_CONTENT, &md)]));
    assert!(s.current().is_some());
    let mut partial = pairs(&[(METADATA_CONTENT, &md), (ROLES_KEY, "groups")]);
    partial.retain(|(k, _)| k != SP_ENTITY_ID);
    s.sync(&partial);
    assert!(s.current().is_none());
    assert!(
        s.error().is_some_and(|e| e.contains(SP_ENTITY_ID)),
        "{:?}",
        s.error()
    );
    let both = pairs(&[
        (METADATA_CONTENT, &md),
        (METADATA_URL, "https://idp.example.com/md"),
    ]);
    s.sync(&both);
    assert!(s.error().is_some_and(|e| e.contains("set one of")));
    let keyless = SamlSlot::new(
        SamlBoot::default(),
        Arc::new(|_| Arc::new(|_| Err(String::new()))),
        Arc::new(|| 0),
    );
    keyless.sync(&pairs(&[(METADATA_CONTENT, &md)]));
    assert!(keyless.current().is_none());
    assert!(
        keyless
            .error()
            .is_some_and(|e| e.contains("OSS_SECURITY_SAML_EXCHANGE_KEY"))
    );
}

// docs/specs/security-parity AC-59
#[test]
fn a_node_file_alone_makes_no_domain() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let s = SamlSlot::new(
        SamlBoot {
            file: Some(md.into_bytes()),
            ..boot()
        },
        Arc::new(|_| Arc::new(|_| Err(String::new()))),
        Arc::new(|| 1_796_637_660),
    );
    s.sync(&pairs(&[]));
    assert!(s.current().is_some(), "the file with the names");
    s.sync(&[]);
    assert!(s.current().is_none(), "removing the settings turns it off");
    assert_eq!(s.error(), None);
}

// docs/specs/security-parity AC-59
#[test]
fn followers_read_the_latest_settings() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let s = slot(Arc::new(Mutex::new(Err("down".into()))), Arc::default());
    let latest = Mutex::new(pairs(&[(METADATA_CONTENT, &md)]));
    s.follow(&|| latest.lock().unwrap().clone());
    assert!(s.current().is_some());
    // A follower woken for an older change still reads what is in force now.
    *latest.lock().unwrap() = Vec::new();
    s.follow(&|| latest.lock().unwrap().clone());
    assert!(s.current().is_none());
}

#[test]
fn a_fixed_slot_serves_its_domain() {
    let idp = Idp::new();
    let md = idp.metadata("https://idp.example.com/sso", None);
    let s = slot(Arc::new(Mutex::new(Err("down".into()))), Arc::default());
    s.sync(&pairs(&[(METADATA_CONTENT, &md)]));
    let fixed = SamlSlot::fixed(s.current().unwrap());
    assert!(fixed.current().is_some());
}
