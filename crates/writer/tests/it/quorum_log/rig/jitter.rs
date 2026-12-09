//! A peer's wait before it answers: fixed, or drawn from an exponential
//! around a mean (so a measured p99 is not window arithmetic). Each thread
//! draws from its own generator; which thread draws when depends on
//! scheduling, so the distribution repeats run to run, the draws do not.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::Mode;

/// Hands each thread's generator a different odd seed.
static SEEDS: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);

thread_local! {
    /// This thread's xorshift state (never 0).
    static STATE: Cell<u64> = Cell::new(
        SEEDS.fetch_add(0x6A09_E667_F3BC_C909, Ordering::Relaxed) | 1,
    );
}

/// Sleeps as `mode` says: its wait for `Slow`, an exponential draw of its
/// mean for `Jittered`, nothing otherwise.
pub(super) fn pause(mode: Mode) {
    let wait = match mode {
        Mode::Slow(wait) => wait,
        Mode::Jittered(mean) => exponential(mean),
        Mode::Up | Mode::Down | Mode::Off => return,
    };
    std::thread::sleep(wait);
}

/// One draw uniform in (0, `max`].
pub(in crate::quorum_log) fn uniform(max: Duration) -> Duration {
    max.mul_f64(unit())
}

/// One draw of an exponential with mean `mean`.
pub(in crate::quorum_log) fn exponential(mean: Duration) -> Duration {
    mean.mul_f64(-unit().ln())
}

/// One draw in (0, 1] from this thread's generator.
fn unit() -> f64 {
    let x = STATE.with(|state| {
        let mut x = state.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        state.set(x);
        x
    });
    ((x >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 1.0)
}
