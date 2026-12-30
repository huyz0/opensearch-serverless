use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;

use super::*;

const HOUR: i64 = 3_600_000;
const NOW: i64 = 1_000 * HOUR;

/// This cluster: the names its catalog holds and those with a release
/// recorded, counting reads; a read of `broken` fails.
#[derive(Default)]
struct Here {
    held: RefCell<BTreeSet<String>>,
    releases: RefCell<BTreeSet<String>>,
    reads: Cell<u64>,
    paced: Cell<u64>,
    broken: Option<&'static str>,
}

impl Look for Here {
    fn held(&self, name: &str) -> Result<bool, String> {
        self.reads.set(self.reads.get().saturating_add(1));
        if self.broken == Some(name) {
            return Err("the store failed".to_owned());
        }
        Ok(self.held.borrow().contains(name))
    }

    fn release(&self, name: &str) -> Result<Option<Release>, String> {
        self.reads.set(self.reads.get().saturating_add(1));
        Ok(self.releases.borrow().contains(name).then(|| Release {
            id: "r".to_owned(),
            uuid: "u".to_owned(),
            expires_millis: NOW,
            stuck: false,
        }))
    }

    fn pace(&self) {
        self.paced.set(self.paced.get().saturating_add(1));
    }
}

fn index(name: &str, uuid: &str, created: i64) -> JavaIndex {
    JavaIndex {
        name: name.to_owned(),
        uuid: uuid.to_owned(),
        created_millis: created,
        hybrid: false,
        mark: None,
        default_pipeline: false,
    }
}

fn many(n: usize) -> Vec<JavaIndex> {
    (0..n)
        .map(|i| index(&format!("idx-{i}"), &format!("u{i}"), NOW - 2 * HOUR))
        .collect()
}

#[test]
fn a_check_reads_the_catalog_once_a_name_and_then_only_for_new_names_at_any_count() {
    for n in [10, 10_000] {
        let here = Here::default();
        let mut settled = Settled::default();
        let mut java = many(n);
        let first = check(&java, &mut settled, &here, (NOW, 24 * HOUR)).expect("checks");
        assert_eq!(
            first.reads, n as u64,
            "the first check reads each name once"
        );
        assert_eq!(here.paced.get(), n as u64, "every read is paced");
        let again = check(&java, &mut settled, &here, (NOW + HOUR, 24 * HOUR)).expect("checks");
        assert_eq!(
            again.reads, 0,
            "a check with no new index reads nothing, at {n} indices"
        );
        java.push(index("fresh", "uf", NOW - 2 * HOUR));
        let third = check(&java, &mut settled, &here, (NOW + 2 * HOUR, 24 * HOUR)).expect("checks");
        assert_eq!(third.reads, 1, "only the new index is read");
        assert_eq!(here.reads.get(), n as u64 + 1);
    }
}

#[test]
fn a_name_the_catalog_takes_soon_after_java_created_it_is_found_shadowed() {
    let here = Here::default();
    let mut settled = Settled::default();
    // Java created it a minute ago; a route node's kept 404 may still
    // create it here.
    let java = vec![index("logs", "u1", NOW - 60_000)];
    let first = check(&java, &mut settled, &here, (NOW, 24 * HOUR)).expect("checks");
    assert!(first.shadowed.is_empty());
    here.held.borrow_mut().insert("logs".to_owned());
    let second = check(&java, &mut settled, &here, (NOW + 300_000, 24 * HOUR)).expect("checks");
    assert_eq!(
        second.shadowed,
        vec!["logs".to_owned()],
        "not settled before SETTLE_MILLIS"
    );
}

#[test]
fn a_shadowed_name_is_read_at_every_check_and_clears_once_one_home_drops_it() {
    let here = Here::default();
    here.held.borrow_mut().insert("logs".to_owned());
    let mut settled = Settled::default();
    let java = vec![index("logs", "u1", NOW - 2 * HOUR)];
    for at in [NOW, NOW + HOUR] {
        let found = check(&java, &mut settled, &here, (at, 24 * HOUR)).expect("checks");
        assert_eq!(found.shadowed, vec!["logs".to_owned()]);
        assert_eq!(
            found.reads, 2,
            "the catalog and the release record, each check"
        );
    }
    here.held.borrow_mut().clear();
    let found = check(&java, &mut settled, &here, (NOW + 2 * HOUR, 24 * HOUR)).expect("checks");
    assert!(found.shadowed.is_empty());
    let after = check(&java, &mut settled, &here, (NOW + 3 * HOUR, 24 * HOUR)).expect("checks");
    assert_eq!(after.reads, 0, "settled once the catalog dropped it");
}

#[test]
fn a_name_under_a_release_is_never_shadowed() {
    let here = Here::default();
    here.held
        .borrow_mut()
        .extend(["recorded".to_owned(), "marked".to_owned()]);
    here.releases.borrow_mut().insert("recorded".to_owned());
    let mut marked = index("marked", "u2", NOW - 2 * HOUR);
    marked.mark = Some("u:r".to_owned());
    let java = vec![index("recorded", "u1", NOW - 2 * HOUR), marked];
    let found = check(&java, &mut Settled::default(), &here, (NOW, 24 * HOUR)).expect("checks");
    assert!(found.shadowed.is_empty(), "{found:?}");
}

#[test]
fn a_name_java_made_again_is_read_again() {
    let here = Here::default();
    let mut settled = Settled::default();
    check(
        &[index("logs", "u1", NOW - 2 * HOUR)],
        &mut settled,
        &here,
        (NOW, 24 * HOUR),
    )
    .expect("checks");
    here.held.borrow_mut().insert("logs".to_owned());
    let java = vec![index("logs", "u2", NOW - HOUR)];
    let found = check(&java, &mut settled, &here, (NOW + HOUR, 24 * HOUR)).expect("checks");
    assert_eq!(found.shadowed, vec!["logs".to_owned()]);
}

#[test]
fn a_listed_hybrid_index_past_its_bound_is_a_placeholder_unless_released() {
    let mut old = index("old", "u1", NOW - 25 * HOUR);
    old.hybrid = true;
    let mut young = index("young", "u2", NOW - 23 * HOUR);
    young.hybrid = true;
    let mut releasing = index("releasing", "u3", NOW - 48 * HOUR);
    releasing.hybrid = true;
    releasing.mark = Some("u3:r".to_owned());
    let stock = index("stock", "u4", NOW - 48 * HOUR);
    let java = vec![old, young, releasing, stock];
    let found = check(
        &java,
        &mut Settled::default(),
        &Here::default(),
        (NOW, 24 * HOUR),
    )
    .expect("checks");
    assert_eq!(found.placeholders, vec!["old".to_owned()]);
}

#[test]
fn dot_names_are_never_read() {
    let here = Here::default();
    let java = vec![index(".kibana", "u1", NOW - 2 * HOUR)];
    let found = check(&java, &mut Settled::default(), &here, (NOW, 24 * HOUR)).expect("checks");
    assert_eq!((found.reads, here.reads.get()), (0, 0));
}

#[test]
fn a_failed_read_keeps_what_was_settled() {
    let mut settled = Settled::default();
    check(&many(3), &mut settled, &Here::default(), (NOW, 24 * HOUR)).expect("checks");
    assert_eq!(settled.len(), 3);
    let broken = Here {
        broken: Some("new"),
        ..Here::default()
    };
    let mut java = many(3);
    java.push(index("new", "un", NOW - 2 * HOUR));
    assert!(check(&java, &mut settled, &broken, (NOW, 24 * HOUR)).is_err());
    assert_eq!(settled.len(), 3);
}

#[test]
fn stock_indices_with_a_default_pipeline_are_found_without_a_read() {
    let here = Here::default();
    let mut settled = Settled::default();
    let mut java = many(2);
    for index in &mut java {
        index.default_pipeline = true;
    }
    java.push(JavaIndex {
        default_pipeline: true,
        ..index(".system", "us", NOW - 2 * HOUR)
    });
    java.push(JavaIndex {
        default_pipeline: true,
        ..index(".ds-app-000001", "ud", NOW - 2 * HOUR)
    });
    let first = check(&java, &mut settled, &here, (NOW, 24 * HOUR)).expect("checks");
    assert_eq!(
        first.pipelines,
        ["idx-0", "idx-1", ".ds-app-000001"],
        "a backing index takes its stream's writes; other dot names are never sent"
    );
    let again = check(&java, &mut settled, &here, (NOW + HOUR, 24 * HOUR)).expect("checks");
    assert_eq!(again.reads, 0, "settled names cost no read");
    assert_eq!(again.pipelines.len(), 3, "found on every check");
}
