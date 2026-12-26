use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use oss_doc::mapping::json::parse;
use oss_writer::bulk::{Action, Kind as OpKind};
use oss_writer::index::Expect;

use super::{Guard, Guards, Route};

fn action(kind: OpKind, if_seq_no: Option<i64>) -> Action {
    let mut expect = Expect::default();
    if let Some(n) = if_seq_no {
        expect.if_seq_no = n;
        expect.if_primary_term = 1;
    }
    Action {
        kind,
        index: None,
        id: None,
        routing: None,
        create: false,
        expect,
        pipeline: None,
        require_alias: false,
    }
}

fn route(guard: &Guard, kind: OpKind, source: &[u8]) -> Route {
    guard.route(&action(kind, None), source)
}
use crate::writer::migrate::subset::{Kind, Subset};

fn subset(text: &str) -> Subset {
    Subset::parse(&parse(text.as_bytes()).expect("json")).expect("subset")
}

fn tenant_a(window: Duration) -> Guard {
    let kinds = HashMap::from([("tenant".to_owned(), Kind::Keyword)]);
    Guard::new(
        "dst",
        Some(subset(r#"{"term":{"tenant":"a"}}"#)),
        kinds,
        window,
    )
}

#[test]
fn a_whole_index_guard_sends_every_write_to_the_target() {
    let guard = Guard::new("dst", None, HashMap::new(), Duration::from_secs(60));
    assert_eq!(guard.target(), "dst");
    for kind in [OpKind::Index, OpKind::Create, OpKind::Delete] {
        assert_eq!(route(&guard, kind, b"{}"), Route::Target, "{kind:?}");
    }
    // Conditional on the source's sequence numbers, or partial: refused.
    assert_eq!(
        guard.route(&action(OpKind::Index, Some(3)), b"{}"),
        Route::Refuse
    );
    assert_eq!(route(&guard, OpKind::Update, b"{}"), Route::Refuse);
}

#[test]
fn a_subset_guard_follows_the_subset_rule() {
    let guard = tenant_a(Duration::from_secs(60));
    assert_eq!(
        route(&guard, OpKind::Index, br#"{"tenant":"a"}"#),
        Route::Target
    );
    assert_eq!(
        route(&guard, OpKind::Create, br#"{"tenant":"a"}"#),
        Route::Target
    );
    // A document out of the subset stays in the source, and leaves the target.
    assert_eq!(
        route(&guard, OpKind::Index, br#"{"tenant":"b"}"#),
        Route::SourceAndDelete
    );
    assert_eq!(route(&guard, OpKind::Delete, b""), Route::SourceAndDelete);
    // A conditional write the target would take is refused; one the source
    // keeps is the source's to check.
    assert_eq!(
        guard.route(&action(OpKind::Index, Some(3)), br#"{"tenant":"a"}"#),
        Route::Refuse
    );
    assert_eq!(
        guard.route(&action(OpKind::Index, Some(3)), br#"{"tenant":"b"}"#),
        Route::SourceAndDelete
    );
    // A partial update cannot be placed without the whole document.
    assert_eq!(
        route(&guard, OpKind::Update, br#"{"doc":{"tenant":"a"}}"#),
        Route::Refuse
    );
    // A source that is not JSON is the source shard's to refuse.
    assert_eq!(route(&guard, OpKind::Index, b"{"), Route::SourceAndDelete);
}

#[test]
fn a_guard_past_its_window_lets_every_write_into_the_source() {
    let guard = tenant_a(Duration::ZERO);
    assert_eq!(
        route(&guard, OpKind::Index, br#"{"tenant":"a"}"#),
        Route::Source
    );
    assert!(!guard.live());
}

#[test]
fn guards_are_found_by_index_until_their_window_ends() {
    let guards = Guards::default();
    assert!(guards.get("u1").is_none(), "none before any");
    guards.add("u1", Arc::new(tenant_a(Duration::from_secs(60))));
    guards.add("u2", Arc::new(tenant_a(Duration::ZERO)));
    assert_eq!(
        guards.get("u1").map(|g| g.target().to_owned()).as_deref(),
        Some("dst")
    );
    assert!(guards.get("u2").is_none(), "past its window");
    assert!(guards.get("u3").is_none(), "another index");
    assert!(guards.holds("u1"));
    assert!(!guards.holds("u2"));
}
