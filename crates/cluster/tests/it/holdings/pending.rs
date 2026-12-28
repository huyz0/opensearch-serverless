//! docs/specs/ebs-repair AC-3: the pending repairs register.

use oss_cluster::holdings::pending::{Added, PendingRepairs};
use oss_format::{MAX_PENDING, PendingRepair, pending_repairs_key};

use super::Counted;

fn entry(node: &str, ephemeral: &str, since: i64) -> PendingRepair {
    PendingRepair {
        node_id: node.to_owned(),
        ephemeral_id: ephemeral.to_owned(),
        dead_since: since,
    }
}

// docs/specs/ebs-repair AC-3
#[test]
fn deaths_are_added_once_replaced_by_a_later_one_and_removed_by_process() {
    let state = Counted::new();
    let pending = PendingRepairs::new(&*state, "b/").unwrap();
    assert!(pending.read().unwrap().1.is_empty());
    assert_eq!(pending.add(&entry("n2", "e1", 10)).unwrap(), Added::Added);
    assert_eq!(pending.add(&entry("n1", "e1", 20)).unwrap(), Added::Added);
    let swaps = state.calls().1;
    assert_eq!(pending.add(&entry("n2", "e1", 10)).unwrap(), Added::Present);
    assert_eq!(state.calls().1, swaps, "nothing written");
    assert_eq!(
        pending.add(&entry("n2", "e2", 30)).unwrap(),
        Added::Added,
        "another process owns the record now: it replaces"
    );
    let (_, entries) = pending.read().unwrap();
    assert_eq!(entries, vec![entry("n1", "e1", 20), entry("n2", "e2", 30)]);
    assert!(!pending.remove("n2", "e1").unwrap(), "another process");
    assert!(pending.remove("n2", "e2").unwrap());
    assert_eq!(pending.read().unwrap().1, vec![entry("n1", "e1", 20)]);
    assert!(PendingRepairs::new(&*state, "b").is_err());
}

// docs/specs/ebs-repair AC-3
#[test]
fn a_racing_write_is_kept_and_a_full_register_waits() {
    let state = Counted::new();
    let pending = PendingRepairs::new(&*state, "b/").unwrap();
    pending.add(&entry("n1", "e1", 1)).unwrap();
    // Another coordinator's add lands between this one's read and swap.
    let other = "v1\nn1 e1 1\nn3 e3 3\n".as_bytes().to_vec();
    *state.rewrite_after_read.lock().unwrap() =
        Some((pending_repairs_key("b/").unwrap(), Some(other)));
    assert_eq!(pending.add(&entry("n2", "e2", 2)).unwrap(), Added::Added);
    let ids: Vec<String> = pending
        .read()
        .unwrap()
        .1
        .into_iter()
        .map(|e| e.node_id)
        .collect();
    assert_eq!(ids, ["n1", "n2", "n3"]);
    for i in 0..MAX_PENDING - 3 {
        assert_eq!(
            pending.add(&entry(&format!("m{i:05}"), "e", 1)).unwrap(),
            Added::Added
        );
    }
    assert_eq!(pending.add(&entry("z", "e", 1)).unwrap(), Added::Full);
    assert_eq!(
        pending.add(&entry("n1", "e9", 9)).unwrap(),
        Added::Added,
        "a replacement fits"
    );
}

// docs/specs/ebs-repair AC-4: the probe a coordinator makes of a lost node
#[test]
fn the_owner_probe_names_the_process_that_owns_the_record() {
    let state = Counted::new();
    assert_eq!(
        oss_cluster::holdings::Holdings::owner(&*state, "b/", "node-1").unwrap(),
        None
    );
    drop(super::claim(&state, "e7"));
    let reads = state.calls().0;
    assert_eq!(
        oss_cluster::holdings::Holdings::owner(&*state, "b/", "node-1")
            .unwrap()
            .as_deref(),
        Some("e7")
    );
    assert_eq!(state.calls().0, reads + 1, "one read");
    assert!(oss_cluster::holdings::Holdings::owner(&*state, "b/", "a/b").is_err());
}
