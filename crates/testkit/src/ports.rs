//! Ports a test must name before something binds them: voters list each
//! other's transport addresses up front, and an emulator or node process is
//! told its port on the command line.
//!
//! A port taken by binding to port 0 and closing again lies in the kernel's
//! ephemeral range, where any outgoing connection or another test's
//! `bind(0)` may take it before the intended listener binds it: the node then
//! fails to start ("Address already in use"), or the test speaks to another
//! process's listener. [`spare_port`] hands out ports from below that range
//! instead, and reserves each one across every test process on the machine
//! with an advisory lock on a file named after the port, held until the
//! process exits. A port is handed out only while no other process holds its
//! lock and nothing listens on it.

use std::fs::{File, OpenOptions, TryLockError};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// The first port handed out: above the well-known and registered services
/// a test machine runs.
const LOW: u32 = 10_000;

/// One past the last: Linux's ephemeral range starts at 32768.
const HIGH: u32 = 32_000;

/// How many ports the search walks.
const SPAN: u32 = HIGH - LOW;

/// The locks this process holds, one per port it was handed; they are let
/// go when the process exits. At most one per call to [`spare_port`].
static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

/// Where the per-port lock files live, shared by every test process.
fn lock_dir() -> PathBuf {
    std::env::temp_dir().join("oss-test-ports")
}

/// Where process `pid` starts its search, below [`SPAN`]: processes started
/// together begin far apart, so they rarely meet on the same lock.
fn first_offset(pid: u32) -> u32 {
    pid.wrapping_mul(7_919) % SPAN
}

/// The port the search tries at step `counter`, wrapping around the range.
fn port_at(counter: u32) -> u16 {
    u16::try_from(LOW.saturating_add(counter % SPAN)).expect("below 32000")
}

/// Takes the machine-wide lock on `port`'s file, or `None` when another
/// process (or an earlier call in this one) holds it.
fn reserve(port: u16) -> Option<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir().join(format!("{port}.lock")))
        .ok()?;
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => None,
    }
}

/// A port below the ephemeral range that no other test process on this
/// machine holds and nothing listens on now, kept for this process until it
/// exits: a node restarted on it finds it still unclaimed by other tests.
///
/// # Panics
///
/// When the lock directory cannot be made or no port in the range is free.
pub fn spare_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(u32::MAX);
    let _ = NEXT.compare_exchange(
        u32::MAX,
        first_offset(std::process::id()),
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    std::fs::create_dir_all(lock_dir()).expect("the port lock directory");
    for _ in 0..SPAN {
        let port = port_at(NEXT.fetch_add(1, Ordering::Relaxed));
        let Some(lock) = reserve(port) else { continue };
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            HELD.lock().unwrap_or_else(|e| e.into_inner()).push(lock);
            return port;
        }
    }
    panic!("no free port between {LOW} and {HIGH}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_are_distinct_below_the_ephemeral_range_and_bindable() {
        let ports: Vec<u16> = (0..8).map(|_| spare_port()).collect();
        let mut sorted = ports.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ports.len(), "{ports:?}");
        for p in ports {
            assert!((10_000..32_000).contains(&u32::from(p)), "{p}");
            TcpListener::bind(("127.0.0.1", p)).expect("still free to bind");
        }
    }

    #[test]
    fn a_held_port_is_not_reserved_again() {
        let port = spare_port();
        assert!(reserve(port).is_none(), "the lock on {port} is held");
    }

    #[test]
    fn the_lock_lives_in_the_shared_temp_directory() {
        let port = spare_port();
        let file = std::env::temp_dir()
            .join("oss-test-ports")
            .join(format!("{port}.lock"));
        assert!(file.is_file(), "{}", file.display());
    }

    #[test]
    fn processes_start_apart_and_inside_the_range() {
        for pid in [0, 1, 2, 4_000_000, u32::MAX] {
            assert!(first_offset(pid) < SPAN, "{pid}: {}", first_offset(pid));
        }
        assert_eq!(first_offset(1), 7_919);
        assert_ne!(first_offset(1), first_offset(2));
    }

    #[test]
    fn the_search_steps_one_port_at_a_time_and_wraps() {
        assert_eq!(port_at(0), 10_000);
        assert_eq!(port_at(3), 10_003);
        assert_eq!(port_at(SPAN - 1), 31_999);
        assert_eq!(port_at(SPAN + 5), 10_005);
    }
}
