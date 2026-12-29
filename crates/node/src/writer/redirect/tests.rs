//! Unit tests of the redirect memory and the leaving wait.

use super::*;

fn key(n: u32) -> (String, u32) {
    ("uuid".to_owned(), n)
}

#[test]
fn a_full_memory_is_cleared_before_a_new_shard_is_kept() {
    let mut map = Redirects::new();
    for n in 0..3 {
        assert_eq!(remember(&mut map, key(n), "a", 3), None);
    }
    assert_eq!(remember(&mut map, key(9), "b", 3), None);
    assert_eq!(map.len(), 1);
    assert_eq!(map.get(&key(9)).map(String::as_str), Some("b"));
}

#[test]
fn a_known_shard_is_replaced_without_clearing_and_reports_the_old_holder() {
    let mut map = Redirects::new();
    for n in 0..3 {
        remember(&mut map, key(n), "a", 3);
    }
    assert_eq!(remember(&mut map, key(1), "b", 3).as_deref(), Some("a"));
    assert_eq!(map.len(), 3);
}

mod leaving {
    use super::super::*;

    #[test]
    fn a_group_waiting_for_a_leaver_reads_the_head_a_handful_of_times() {
        let wait = LEAVING_WAIT;
        let mut waited = std::time::Duration::ZERO;
        let mut reads = 1u32;
        while waited < wait {
            waited = waited.saturating_add(leaving_pause(reads - 1));
            reads += 1;
        }
        assert!(reads <= 12, "{reads} reads of the head in {wait:?}");
        assert_eq!(leaving_pause(0), LEAVING_PAUSE);
        assert_eq!(leaving_pause(40), LEAVING_PAUSE_MAX);
    }
}
