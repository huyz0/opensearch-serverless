use std::thread::sleep;
use std::time::Duration;

use super::{Control, current, install};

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
    c.set_timeout(5);
    c.set_cancel_after(40);
    assert!(!c.is_timed_out());
    sleep(Duration::from_millis(15));
    assert!(c.is_timed_out());
    assert!(!c.is_cancelled());
    sleep(Duration::from_millis(45));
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
