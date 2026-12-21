use super::*;

fn lease(roles: &[&str]) -> NodeLease {
    let mut lease = NodeLease::new("n", "e", "a", 0);
    lease.set_roles(roles.iter().map(|r| (*r).to_owned()));
    lease
}

// docs/specs/node-ready-drain AC-4
#[test]
fn a_draining_leases_roles_lose_search_and_keep_the_rest() {
    let readiness = Readiness::new();
    let mut lease = lease(&["ingest", "search"]);
    readiness.stamp(&mut lease);
    assert_eq!(lease.roles(), ["ingest", "search"], "ready: untouched");
    assert!(readiness.start_draining());
    readiness.stamp(&mut lease);
    assert_eq!(lease.roles(), ["ingest"]);
    let mut other = self::lease(&["ingest"]);
    readiness.stamp(&mut other);
    assert_eq!(other.roles(), ["ingest"], "no search role: nothing to take");
}

// docs/specs/node-ready-drain AC-3
#[test]
fn draining_starts_once() {
    let readiness = Readiness::new();
    assert!(readiness.ready());
    assert!(readiness.start_draining());
    assert!(!readiness.start_draining());
    assert!(!readiness.ready());
}

// docs/specs/node-ready-drain AC-6
#[cfg(feature = "reader")]
#[test]
fn the_drain_settle_follows_the_lease_ttl_up_to_a_minute() {
    let settle = |ttl: &'static str| {
        crate::boot::NodeConfig::from_lookup(|key| {
            Some(
                match key {
                    "OSS_NODE_ID" => "n1",
                    "OSS_STORE" => "fs",
                    "OSS_FS_ROOT" => "/tmp/unused",
                    "OSS_LEASE_TTL_MS" => ttl,
                    _ => return None,
                }
                .to_owned(),
            )
        })
        .expect("valid")
        .drain_settle_millis
    };
    assert_eq!(settle("300"), 200);
    assert_eq!(settle("300000"), 60_000);
}

// docs/specs/reader-warm-copy AC-7
#[test]
fn a_warming_node_is_not_ready_and_has_no_search_role_until_it_finishes() {
    let readiness = Readiness::warming();
    assert!(!readiness.ready());
    assert_eq!(readiness.state(), "warming");
    let mut lease = lease(&["ingest", "search"]);
    readiness.stamp(&mut lease);
    assert_eq!(lease.roles(), ["ingest"], "no coordinator ranks it");
    readiness.finish_warming();
    assert!(readiness.ready());
    assert_eq!(readiness.state(), "ready");
    let mut again = self::lease(&["ingest", "search"]);
    readiness.stamp(&mut again);
    assert_eq!(again.roles(), ["ingest", "search"], "the role returns");
}

// docs/specs/reader-warm-copy AC-7
#[test]
fn a_drain_is_reported_over_warming_and_finishing_does_not_undo_it() {
    let readiness = Readiness::warming();
    assert!(readiness.start_draining());
    assert_eq!(readiness.state(), "draining");
    readiness.finish_warming();
    assert!(!readiness.ready(), "still draining");
    assert_eq!(Readiness::new().state(), "ready");
}

// docs/specs/reader-slow-start AC-8
#[test]
fn a_ready_leases_search_since_is_set_once_and_a_warming_one_has_none() {
    let warming = Readiness::warming().stamping_ramp(true);
    let mut l = lease(&["search"]);
    warming.stamp(&mut l);
    assert_eq!(l.search_since, None, "no search role was said");
    warming.finish_warming();
    let mut l = lease(&["search"]);
    warming.stamp(&mut l);
    let since = l.search_since.expect("stamped at ready");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let mut again = lease(&["search"]);
    warming.stamp(&mut again);
    assert_eq!(again.search_since, Some(since), "a renewal keeps it");
    let mut no_search = lease(&["ingest"]);
    warming.stamp(&mut no_search);
    assert_eq!(no_search.search_since, None);
}

// docs/specs/reader-slow-start AC-8a
#[test]
fn the_ramp_the_node_set_rides_in_its_lease() {
    let readiness = Readiness::new().stamping_ramp(true);
    let mut l = lease(&["search"]);
    readiness.stamp(&mut l);
    assert_eq!(l.ramp_permille(), None, "nothing said yet");
    readiness.set_ramp(300);
    let mut l = lease(&["search"]);
    readiness.stamp(&mut l);
    assert_eq!(l.ramp_permille(), Some(300));
}

// docs/specs/reader-slow-start, Switch: off, a search lease is as it always was.
#[test]
fn with_the_slow_start_off_a_ready_lease_says_nothing_of_it() {
    let readiness = Readiness::new();
    readiness.set_ramp(300);
    let mut l = lease(&["search"]);
    readiness.stamp(&mut l);
    assert_eq!((l.search_since, l.ramp_permille()), (None, None));
}

/// An evacuation whose lease phase is fixed.
struct Phased(Option<oss_format::DrainPhase>);

impl Evacuate for Phased {
    fn start(&self) {}

    fn status(&self, _settled: bool) -> String {
        String::new()
    }

    fn lease_phase(&self) -> Option<oss_format::DrainPhase> {
        self.0
    }
}

// docs/specs/ebs-open-items AC-2
#[test]
fn a_draining_lease_says_how_far_its_evacuation_is_and_only_while_draining() {
    use oss_format::DrainPhase;

    let readiness = Readiness::new();
    let mut lease = lease(&["search"]);
    lease.drain = Some(DrainPhase::Drained);
    readiness.stamp(&mut lease);
    assert_eq!(lease.drain, None, "no evacuation: nothing said");
    assert!(readiness.set_evacuation(std::sync::Arc::new(Phased(Some(DrainPhase::Evacuating)))));
    readiness.stamp(&mut lease);
    assert_eq!(
        lease.drain, None,
        "ready: nothing said, whatever it would say"
    );
    assert!(readiness.start_draining());
    readiness.stamp(&mut lease);
    assert_eq!(lease.drain, Some(DrainPhase::Evacuating));
    let other = Readiness::new();
    assert!(other.set_evacuation(std::sync::Arc::new(Phased(None))));
    assert!(other.start_draining());
    let mut quiet = self::lease(&["search"]);
    quiet.drain = Some(DrainPhase::Evacuating);
    other.stamp(&mut quiet);
    assert_eq!(quiet.drain, None, "a stale phase is cleared");
}

// docs/specs/ebs-disk-mark AC-4
#[test]
fn a_lease_loses_search_while_the_disk_mark_is_lost_and_keeps_the_rest() {
    let dir = std::env::temp_dir().join(format!("oss-disk-mark-stamp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let readiness = Readiness::new();
    assert!(!readiness.disk_lost(), "no mark: nothing watched");
    let mark = disk_mark::DiskMark::claim(&dir).expect("claims");
    assert!(readiness.set_disk_mark(mark.clone()));
    assert!(!readiness.set_disk_mark(mark), "set once");
    let mut l = lease(&["ingest", "search"]);
    readiness.stamp(&mut l);
    assert_eq!(l.roles(), ["ingest", "search"], "disk there: untouched");
    std::fs::remove_dir_all(&dir).expect("removes");
    assert!(
        !readiness.disk_lost(),
        "the lease reads only what a probe found"
    );
    assert!(readiness.probe_disk());
    assert!(readiness.disk_lost());
    assert_eq!(readiness.state(), "disk_lost");
    assert!(readiness.ready(), "the drain state is its own");
    readiness.stamp(&mut l);
    assert_eq!(l.roles(), ["ingest"]);
}

// docs/specs/ebs-disk-mark AC-2
#[test]
fn a_mark_that_fails_to_read_counts_as_lost_only_after_three_in_a_row() {
    let dir = std::env::temp_dir().join(format!("oss-disk-mark-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let readiness = Readiness::new();
    let mark = disk_mark::DiskMark::claim(&dir).expect("claims");
    let id = mark.id().to_owned();
    assert!(readiness.set_disk_mark(mark));
    let file = dir.join(disk_mark::FILE);
    std::fs::remove_file(&file).expect("removes");
    std::fs::create_dir(&file).expect("a directory in its place: reads fail");
    assert!(!readiness.probe_disk(), "one failed read");
    assert!(!readiness.probe_disk(), "two");
    assert!(readiness.probe_disk(), "three in a row");
    std::fs::remove_dir(&file).expect("removes");
    std::fs::write(&file, id).expect("its own id again");
    assert!(!readiness.probe_disk(), "back");
    std::fs::remove_dir(&file).ok();
    std::fs::remove_file(&file).expect("removes");
    std::fs::create_dir(&file).expect("again");
    assert!(!readiness.probe_disk(), "the count started over");
    std::fs::remove_dir_all(&dir).expect("cleans");
}
