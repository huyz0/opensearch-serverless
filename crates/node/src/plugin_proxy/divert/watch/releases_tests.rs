use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use super::*;

const NOW: i64 = 1_800_000_000_000;

/// This cluster's release records by name, counting reads.
#[derive(Default)]
struct Records {
    by_name: RefCell<BTreeMap<String, Release>>,
    reads: Cell<u64>,
    broken: bool,
}

impl Look for Records {
    fn held(&self, _: &str) -> Result<bool, String> {
        unreachable!("a release check reads no catalog entry")
    }

    fn release(&self, name: &str) -> Result<Option<Release>, String> {
        self.reads.set(self.reads.get().saturating_add(1));
        if self.broken {
            return Err("the store failed".to_owned());
        }
        Ok(self.by_name.borrow().get(name).cloned())
    }

    fn pace(&self) {}
}

fn record(id: &str, uuid: &str, expires: i64, stuck: bool) -> Release {
    Release {
        id: id.to_owned(),
        uuid: uuid.to_owned(),
        expires_millis: expires,
        stuck,
    }
}

fn index(name: &str, mark: Option<&str>) -> JavaIndex {
    JavaIndex {
        name: name.to_owned(),
        uuid: format!("U-{name}"),
        created_millis: 0,
        hybrid: true,
        mark: mark.map(str::to_owned),
        default_pipeline: false,
    }
}

fn fence(name: &str, release: &str, uuid: &str) -> Fence {
    Fence {
        template: format!("oss-release-{name}-{release}"),
        name: name.to_owned(),
        release: release.to_owned(),
        uuid: uuid.to_owned(),
    }
}

#[test]
fn only_names_a_mark_or_fence_names_are_read_once_each() {
    let records = Records::default();
    let java: Vec<JavaIndex> = (0..1_000)
        .map(|i| index(&format!("plain-{i}"), None))
        .chain([index("moving", Some("U-moving:r1"))])
        .collect();
    let fences = [
        fence("moving", "r1", "U-moving"),
        fence("gone", "r2", "U-g"),
    ];
    records
        .by_name
        .borrow_mut()
        .insert("moving".to_owned(), record("r1", "U-moving", NOW, false));
    let found = check(&java, &fences, (&records, Vec::new()), NOW).expect("checks");
    assert_eq!(found.reads, 2, "moving and gone, once each");
    assert_eq!(records.reads.get(), 2);
    assert_eq!(found.stuck, Vec::<String>::new());
    assert_eq!(
        found.marks,
        Vec::<String>::new(),
        "moving's mark is its live release's"
    );
    assert_eq!(
        found.fences,
        vec!["oss-release-gone-r2".to_owned()],
        "no record"
    );
    let quiet = Records::default();
    let found = check(&java[..10], &[], (&quiet, Vec::new()), NOW).expect("checks");
    assert_eq!((found, quiet.reads.get()), (Found::default(), 0));
}

#[test]
fn a_release_stuck_or_lapsed_past_the_grace_is_stuck() {
    let records = Records::default();
    for (name, r) in [
        ("stuck", record("a", "U-stuck", NOW - 1, true)),
        ("resumed", record("d", "U-resumed", NOW + 60_000, true)),
        (
            "lapsed",
            record("b", "U-lapsed", NOW - STUCK_GRACE_MILLIS - 1, false),
        ),
        (
            "lately",
            record("c", "U-lately", NOW - STUCK_GRACE_MILLIS, false),
        ),
    ] {
        records.by_name.borrow_mut().insert(name.to_owned(), r);
    }
    let java = [
        index("stuck", Some("U-stuck:a")),
        index("lapsed", Some("U-lapsed:b")),
        index("lately", Some("U-lately:c")),
        index("resumed", Some("U-resumed:d")),
    ];
    let found = check(&java, &[], (&records, Vec::new()), NOW).expect("checks");
    assert_eq!(
        found.stuck,
        vec!["lapsed".to_owned(), "stuck".to_owned()],
        "a resumed run holding its claim is not stuck"
    );
    assert!(found.marks.is_empty());
}

#[test]
fn a_mark_or_fence_of_another_release_or_uuid_is_left_behind() {
    let records = Records::default();
    records
        .by_name
        .borrow_mut()
        .insert("x".to_owned(), record("now", "U-x", NOW, false));
    let java = [
        index("x", Some("U-x:before")),
        index("bare", Some("no-colon")),
        index("none", Some("U-none:r")),
    ];
    let mut old = fence("x", "now", "U-old");
    old.template = "oss-release-x-old".to_owned();
    let fences = [fence("x", "now", "U-x"), fence("x", "before", "U-x"), old];
    let found = check(&java, &fences, (&records, Vec::new()), NOW).expect("checks");
    assert_eq!(found.marks, vec!["x", "bare", "none"]);
    assert_eq!(
        found.fences,
        vec![
            "oss-release-x-before".to_owned(),
            "oss-release-x-old".to_owned()
        ]
    );
    assert_eq!(found.reads, 3, "x, bare and none");
}

#[test]
fn a_record_that_cannot_be_read_fails_the_check() {
    let records = Records {
        broken: true,
        ..Records::default()
    };
    assert!(
        check(
            &[index("x", Some("U-x:r"))],
            &[],
            (&records, Vec::new()),
            NOW
        )
        .is_err()
    );
}

#[test]
fn a_record_a_pass_read_is_judged_and_not_read_again() {
    let records = Records::default();
    let read = vec![
        ("held".to_owned(), record("r", "U-held", NOW - 1, true)),
        ("fenced".to_owned(), record("f", "U-fenced", NOW, false)),
    ];
    let found = check(
        &[index("held", None)],
        &[fence("fenced", "f", "U-fenced")],
        (&records, read),
        NOW,
    )
    .expect("checks");
    assert_eq!(records.reads.get(), 0, "no record read again");
    assert_eq!(
        found.stuck,
        vec!["held".to_owned()],
        "stuck with no mark or fence"
    );
    assert!(
        found.fences.is_empty(),
        "the fence's live record was read by the pass"
    );
}
