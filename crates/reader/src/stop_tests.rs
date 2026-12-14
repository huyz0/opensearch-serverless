use std::thread::sleep;
use std::time::Duration;

use crate::stop::{Control, current, install, limits_of};

#[test]
fn a_new_search_has_no_limit() {
    let c = Control::new();
    assert!(!c.is_cancelled());
    assert!(!c.is_timed_out());
}

#[test]
fn cancel_sets_the_flag() {
    let c = Control::new();
    c.cancel();
    assert!(c.is_cancelled());
    assert!(!c.is_timed_out());
}

#[test]
fn the_time_limits_are_read_from_the_start() {
    let c = Control::new();
    c.set_timeout(30);
    c.set_cancel_after(300);
    assert!(!c.is_timed_out());
    sleep(Duration::from_millis(40));
    assert!(c.is_timed_out());
    assert!(!c.is_cancelled());
    sleep(Duration::from_millis(300));
    assert!(c.is_cancelled());
}

#[test]
fn zero_is_no_limit() {
    let c = Control::new();
    c.set_timeout(0);
    c.set_cancel_after(0);
    sleep(Duration::from_millis(3));
    assert!(!c.is_timed_out());
    assert!(!c.is_cancelled());
}

#[test]
fn the_installed_control_is_this_threads_until_dropped() {
    assert!(current().is_none());
    let outer = Control::new();
    let inner = Control::new();
    let a = install(&outer);
    {
        let _b = install(&inner);
        assert!(std::sync::Arc::ptr_eq(&current().unwrap(), &inner));
    }
    assert!(std::sync::Arc::ptr_eq(&current().unwrap(), &outer));
    drop(a);
    assert!(current().is_none());
}

#[test]
fn the_url_interval_replaces_the_default_and_a_request_cannot_lift_it() {
    assert_eq!(limits_of(None, 0, 0), (0, 0));
    assert_eq!(limits_of(None, 7_000, 9_000), (7_000, 9_000));
    assert_eq!(limits_of(Some("2s"), 7_000, 0), (2_000, 0));
    // `-1`, `0` and text that is no time value leave the default.
    for none in ["-1", "0", "soon"] {
        assert_eq!(limits_of(Some(none), 7_000, 0), (7_000, 0), "{none}");
    }
}

#[test]
fn the_check_interval_is_a_dynamic_node_setting_from_zero_to_a_million() {
    use oss_types::settings::Scope;
    let s = crate::stop::CHECK_INTERVAL_DOCS.setting();
    assert_eq!(s.key, "serverless.search.check_interval_docs");
    assert!(s.dynamic);
    assert_eq!(s.scope, Scope::Node);
    assert!(s.check("0").is_ok() && s.check("1048576").is_ok());
    assert!(s.check("-1").is_err() && s.check("1048577").is_err());
}

#[test]
fn a_shard_guard_carries_the_check_window_and_leaves_no_scope_behind() {
    assert!(
        Control::new().enter_shard(|| panic!("asked")).is_none(),
        "no limit, no scope, and the window is not asked"
    );
    let c = Control::new();
    c.set_timeout(600_000);
    {
        let _g = c.enter_shard(|| 777).expect("limited");
        assert_eq!(lucene_util::memory::check_docs(), 777);
        assert!(lucene_util::memory::in_scope());
    }
    assert!(
        !lucene_util::memory::in_scope(),
        "the guard left the thread"
    );
    let _g = c.enter_shard(|| -5).expect("limited");
    assert_eq!(
        lucene_util::memory::check_docs(),
        0,
        "a negative window is none"
    );
}

#[test]
fn a_cancel_racing_the_entry_of_a_shard_reaches_its_scope() {
    for _ in 0..200 {
        let c = Control::new();
        c.set_timeout(600_000);
        let racer = {
            let c = std::sync::Arc::clone(&c);
            std::thread::spawn(move || c.cancel())
        };
        let _g = c.enter_shard(|| 0).expect("limited");
        racer.join().expect("joins");
        assert!(lucene_util::memory::should_stop(), "the cancel was missed");
    }
}

#[test]
fn a_search_already_cancelled_enters_a_cancelled_scope() {
    let c = Control::new();
    c.cancel();
    let _g = c.enter_shard(|| 0).expect("a cancelled search enters");
    assert!(lucene_util::memory::should_stop());
}
