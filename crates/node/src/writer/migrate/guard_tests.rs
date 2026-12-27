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
        migration: None,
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
    let guard = Guard::new(
        "dst",
        Some(subset(r#"{"term":{"tenant":"a"}}"#)),
        kinds,
        window,
    );
    guard.start();
    guard
}

#[test]
fn a_whole_index_guard_sends_every_write_to_the_target() {
    let guard = Guard::new("dst", None, HashMap::new(), Duration::from_secs(60));
    assert_eq!(guard.target(), "dst");
    // Its window opens at the cutover, not when it is made.
    assert!(!guard.live());
    assert_eq!(route(&guard, OpKind::Index, b"{}"), Route::Source);
    guard.start();
    assert!(guard.live() && !guard.is_subset());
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
    // A write conditional on the source's sequence numbers is refused: the
    // source's copy may be stale.
    assert_eq!(
        guard.route(&action(OpKind::Index, Some(3)), br#"{"tenant":"a"}"#),
        Route::Refuse
    );
    assert_eq!(
        guard.route(&action(OpKind::Index, Some(3)), br#"{"tenant":"b"}"#),
        Route::Refuse
    );
    assert_eq!(
        guard.route(&action(OpKind::Delete, Some(3)), b""),
        Route::Refuse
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
    // The rule itself, for the follow-ups of an item routed in the window.
    assert_eq!(
        guard.rule(&action(OpKind::Index, None), br#"{"tenant":"b"}"#),
        Route::SourceAndDelete
    );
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
    assert!(
        guards.get("u2").is_some_and(|g| !g.live()),
        "past its window, found through its grace"
    );
    assert!(guards.get("u3").is_none(), "another index");
    assert!(guards.holds("u1"));
    assert!(!guards.holds("u2"));
}

#[test]
fn a_migrating_index_is_held_until_its_migrations_end() {
    let guards = Guards::default();
    let one = guards.migrating("u1");
    let two = guards.migrating("u1");
    assert!(guards.holds("u1") && !guards.holds("u2"));
    drop(one);
    assert!(guards.holds("u1"), "one migration still runs");
    drop(two);
    assert!(!guards.holds("u1"));
}
