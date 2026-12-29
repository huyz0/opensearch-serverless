use std::collections::HashMap;
use std::sync::Arc;

use super::{Item, Queue};
use crate::index_assemble::migration_route::runner::Control;

fn control(tenant: &str, source: &str, target: &str) -> Arc<Control> {
    Arc::new(Control::new((source, target), None, tenant))
}

fn ready(queue: &Queue, id: &str, tenant: &str, (source, target): (&str, &str)) {
    let item = Item::new(id, tenant, 1, control(tenant, source, target));
    queue.push(item, (100_000, 100_000)).expect("added");
    queue.ready(id);
}

#[test]
fn one_tenants_many_starts_do_not_starve_anothers_one() {
    let queue = Queue::default();
    for n in 0..1_000 {
        ready(
            &queue,
            &format!("a{n}"),
            "a",
            (&format!("sa{n}"), &format!("ta{n}")),
        );
    }
    ready(&queue, "b0", "b", ("sb", "tb"));
    let mut running = HashMap::new();
    // Tenant a holds the slot that frees: b, with none running, goes next.
    running.insert("a-run".to_owned(), control("a", "x", "y"));
    let next = queue.pick(&running, 0).expect("one waits");
    assert_eq!(next.id, "b0");
    let next = queue.pick(&running, 0).expect("a waits");
    assert_eq!(next.id, "a0", "a tenant's own go first in, first out");
    assert_eq!(queue.len(), 999);
}

#[test]
fn the_tenant_with_fewest_runs_goes_first_then_the_one_served_longest_ago() {
    let queue = Queue::default();
    for (id, tenant) in [
        ("a1", "a"),
        ("a2", "a"),
        ("b1", "b"),
        ("b2", "b"),
        ("c1", "c"),
    ] {
        ready(&queue, id, tenant, (&format!("s{id}"), &format!("t{id}")));
    }
    let mut running = HashMap::new();
    running.insert("r1".to_owned(), control("a", "x1", "y1"));
    running.insert("r2".to_owned(), control("a", "x2", "y2"));
    running.insert("r3".to_owned(), control("b", "x3", "y3"));
    assert_eq!(queue.pick(&running, 0).expect("waits").id, "c1", "none run");
    running.insert("c1".to_owned(), control("c", "sc1", "tc1"));
    // b and c run one each, a two: b, never served, goes before c.
    assert_eq!(queue.pick(&running, 0).expect("waits").id, "b1");
    running.remove("r1");
    running.remove("r2");
    // a runs none now.
    assert_eq!(queue.pick(&running, 0).expect("waits").id, "a1");
}

#[test]
fn a_start_overlapping_a_run_waits_and_its_tenants_next_goes() {
    let queue = Queue::default();
    ready(&queue, "a1", "a", ("src", "t1"));
    ready(&queue, "a2", "a", ("s2", "t2"));
    let mut running = HashMap::new();
    running.insert("r".to_owned(), control("z", "other", "src"));
    assert_eq!(queue.pick(&running, 0).expect("waits").id, "a2");
    assert!(queue.pick(&running, 0).is_none(), "a1 overlaps the run");
    running.clear();
    assert_eq!(queue.pick(&running, 0).expect("waits").id, "a1");
    assert!(
        queue
            .overlapping(&control("q", "t2", "elsewhere"))
            .is_none()
    );
}

#[test]
fn the_bounds_refuse_and_a_start_not_ready_is_never_handed_out() {
    let queue = Queue::default();
    let item = |id: &str, tenant: &str| Item::new(id, tenant, 1, control(tenant, id, id));
    assert!(queue.push(item("a1", "a"), (3, 2)).is_ok());
    assert!(queue.push(item("a2", "a"), (3, 2)).is_ok());
    let (full, tenant) = queue.push(item("a3", "a"), (3, 2)).expect_err("a holds 2");
    assert_eq!(full, super::Full::Tenant);
    assert!(tenant.contains("tenant [a]"), "{tenant}");
    let (full, _) = queue.push(item("a1", "z"), (3, 2)).expect_err("a1 waits");
    assert_eq!(full, super::Full::Held, "an id waits once");
    assert!(queue.push(item("b1", "b"), (3, 2)).is_ok());
    let (full, total) = queue.push(item("c1", "c"), (3, 2)).expect_err("3 wait");
    assert_eq!(full, super::Full::Node);
    assert!(total.contains("3 migration starts"), "{total}");
    assert!(queue.pick(&HashMap::new(), 0).is_none(), "no record yet");
    assert_eq!(
        queue.overlapping(&control("x", "a2", "q")),
        Some("a2".to_owned())
    );
    queue.ready("b1");
    assert_eq!(queue.pick(&HashMap::new(), 0).expect("ready").id, "b1");
    assert!(queue.holds("a1"));
    assert_eq!(queue.remove("a1").map(|i| i.id), Some("a1".to_owned()));
    assert!(!queue.holds("a1"));
    assert_eq!(queue.len(), 1);
}

#[test]
fn a_stall_holds_every_start_back_doubles_and_never_wakes_once_due() {
    let queue = Queue::default();
    ready(&queue, "a1", "a", ("s", "t"));
    queue.stall(1_000);
    assert!(queue.pick(&HashMap::new(), 1_500).is_none());
    assert!(!queue.has_pickable(&HashMap::new(), 1_500));
    assert_eq!(
        queue.next(1_500),
        Some(std::time::Duration::from_millis(500))
    );
    queue.stall(2_000);
    assert_eq!(
        queue.next(2_000),
        Some(std::time::Duration::from_millis(2_000))
    );
    // Due, but behind full slots: no wake, so the adopter never spins.
    assert_eq!(queue.next(4_000), None);
    assert!(queue.has_pickable(&HashMap::new(), 4_000));
    queue.unstall();
    assert_eq!(queue.next(0), None);
}

#[test]
fn a_start_put_back_waits_its_backoff_and_its_tenants_next_goes_meanwhile() {
    let queue = Queue::default();
    ready(&queue, "a1", "a", ("s1", "t1"));
    ready(&queue, "a2", "a", ("s2", "t2"));
    let mut first = queue.pick(&HashMap::new(), 0).expect("a1");
    assert_eq!(first.id, "a1");
    first.tries = 2;
    queue.put_back(first, 10_000);
    assert_eq!(
        queue.next(10_000),
        Some(std::time::Duration::from_millis(4_000))
    );
    assert_eq!(queue.pick(&HashMap::new(), 10_000).expect("a2").id, "a2");
    assert!(queue.pick(&HashMap::new(), 13_999).is_none());
    assert_eq!(queue.pick(&HashMap::new(), 14_000).expect("due").id, "a1");
}

#[test]
fn a_tenant_served_lately_waits_behind_one_never_served_though_its_line_emptied() {
    let queue = Queue::default();
    ready(&queue, "a1", "a", ("s1", "t1"));
    assert_eq!(queue.pick(&HashMap::new(), 0).expect("a1").id, "a1");
    ready(&queue, "b1", "b", ("s2", "t2"));
    ready(&queue, "a2", "a", ("s3", "t3"));
    assert_eq!(queue.pick(&HashMap::new(), 0).expect("b first").id, "b1");
}
