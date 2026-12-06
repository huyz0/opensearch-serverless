//! Heap accounting for each separately admitted merge.

use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use oss_testkit::PeakWindow;
use oss_writer::index::{MergeGate, MergeGuard};

use super::ALLOC;

#[derive(Default)]
struct MergeMemory {
    starts: AtomicUsize,
    requested: AtomicU64,
    peak: AtomicUsize,
}

#[derive(Clone)]
pub(super) struct MergeMeter {
    stats: Arc<MergeMemory>,
    enforce: bool,
}

struct MergeWindow {
    measurement: Arc<MergeMemory>,
    window: PeakWindow<'static>,
    reserved: usize,
    prior_process_peak: usize,
    enforce: bool,
}

impl Drop for MergeWindow {
    fn drop(&mut self) {
        if self.enforce {
            ALLOC.set_limit(usize::MAX).expect("remove merge heap cap");
        }
        let peak = self.window.peak_bytes();
        let current_process_peak = ALLOC.max_allocated();
        let prior_excess = self
            .prior_process_peak
            .saturating_sub(self.window.baseline());
        let reserved = self.reserved;
        println!(
            "merge window: reserved={reserved} B, upper={peak} B, pre-existing upper={prior_excess} B, new process peak={}",
            current_process_peak > self.prior_process_peak
        );
        self.measurement.peak.fetch_max(peak, Ordering::Relaxed);
    }
}

impl MergeGate for MergeMeter {
    fn try_start(&self, bytes: u64) -> Option<Box<dyn MergeGuard>> {
        self.stats.starts.fetch_add(1, Ordering::Relaxed);
        self.stats.requested.fetch_max(bytes, Ordering::Relaxed);
        let reserved = usize::try_from(bytes).unwrap_or(usize::MAX);
        let guard = Box::new(MergeWindow {
            measurement: Arc::clone(&self.stats),
            window: PeakWindow::start(&ALLOC),
            reserved,
            prior_process_peak: ALLOC.max_allocated(),
            enforce: self.enforce,
        });
        if self.enforce {
            // The standalone measurement runs one test and admits one merge
            // at a time. Cap this window so earlier allocator high water
            // cannot distort the check. The allocator refuses requests
            // past the cap. Fallible allocations may recover.
            println!("enforcing merge heap reservation of {reserved} B");
            ALLOC
                .set_limit(ALLOC.allocated().saturating_add(reserved))
                .expect("set merge heap cap");
        }
        Some(guard)
    }
}

impl MergeMeter {
    pub(super) fn new(enforce: bool) -> Self {
        Self {
            stats: Arc::new(MergeMemory::default()),
            enforce,
        }
    }

    pub(super) fn report(&self) {
        let starts = self.stats.starts.load(Ordering::Relaxed);
        let requested = self.stats.requested.load(Ordering::Relaxed);
        let peak = self.stats.peak.load(Ordering::Relaxed);
        assert!(starts > 0, "use at least three segments to measure merges");
        println!(
            "merge: starts={starts}, largest requested reservation={requested} B, upper bound on additional heap={peak} B",
        );
    }
}
