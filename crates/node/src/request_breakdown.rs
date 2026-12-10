//! Where the time of a search or a get went, always on and in a fixed set
//! of series: per kind and per source the request was served from, a
//! histogram of the time before its fan-out over shards (coordination), of
//! the fan-out itself (the wait for the slowest shard) and of what came
//! after (the merge, the fetch and the render), and the thread time spent
//! in the shard, in opening one, in rechecking one and in store calls,
//! with the store requests and bytes. The request's own tally
//! ([`oss_blob::cost::RequestCost`]) is read once, when the request ends:
//! a request adds a handful of relaxed atomic adds and no store request.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::S3Op;
use oss_blob::cost::{Part, RequestCost};

use super::request_stats::Kind;

/// The upper bounds of the duration buckets, in microseconds; a last bucket
/// takes the rest.
const BOUNDS_US: [u64; 13] = [
    50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 1_000_000,
];

/// Where a request's data came from, by the furthest it had to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// Every shard it used was held open and nothing reached the store.
    Memory,
    /// A held shard read the store: a page the cache did not hold.
    Store,
    /// The request opened a shard.
    ColdOpen,
}

impl Source {
    const ALL: [Source; 3] = [Source::Memory, Source::Store, Source::ColdOpen];

    fn name(self) -> &'static str {
        match self {
            Source::Memory => "memory",
            Source::Store => "store",
            Source::ColdOpen => "cold_open",
        }
    }

    fn slot(self) -> usize {
        match self {
            Source::Memory => 0,
            Source::Store => 1,
            Source::ColdOpen => 2,
        }
    }

    /// The source a finished request's tally shows.
    pub(crate) fn of(cost: &RequestCost) -> Self {
        if cost.part_calls(Part::Open) > 0 {
            Source::ColdOpen
        } else if cost.read_store() {
            Source::Store
        } else {
            Source::Memory
        }
    }
}

/// The wall-clock phases of a request that fanned out.
const PHASES: [&str; 3] = ["coordinate", "shard_wait", "reduce"];

/// The kinds the breakdown follows.
const KINDS: [Kind; 2] = [Kind::Search, Kind::Get];

fn kind_slot(kind: Kind) -> Option<usize> {
    KINDS.iter().position(|k| *k == kind)
}

#[derive(Default)]
struct Histogram {
    /// Requests by duration bucket, not cumulative; the last is `+Inf`.
    buckets: [AtomicU64; 14],
    sum_micros: AtomicU64,
}

impl Histogram {
    fn add(&self, nanos: u64) {
        let micros = nanos / 1_000;
        let at = BOUNDS_US
            .iter()
            .position(|b| micros <= *b)
            .unwrap_or(BOUNDS_US.len());
        self.buckets[at].fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Cell {
    requests: AtomicU64,
    /// Requests that fanned out, which the phases are of.
    fanned: AtomicU64,
    phases: [Histogram; 3],
    part_micros: [AtomicU64; 4],
    part_calls: [AtomicU64; 4],
    store_requests: AtomicU64,
    store_bytes: AtomicU64,
    /// Microseconds of the coordination spent in store calls.
    coordinate_store_micros: AtomicU64,
}

/// The breakdown of one node's searches and gets.
#[derive(Default)]
pub struct Breakdown {
    cells: [[Cell; 3]; 2],
}

impl Breakdown {
    /// Adds a finished request of `kind` from its tally.
    pub(crate) fn record(&self, kind: Kind, cost: &RequestCost) {
        let Some(k) = kind_slot(kind) else {
            return;
        };
        let cell = &self.cells[k][Source::of(cost).slot()];
        cell.requests.fetch_add(1, Ordering::Relaxed);
        if let Some(coordinate) = cost.coordinate_nanos() {
            let wait = cost.fan_out_nanos();
            let reduce = cost
                .elapsed_nanos()
                .saturating_sub(coordinate)
                .saturating_sub(wait);
            cell.fanned.fetch_add(1, Ordering::Relaxed);
            cell.coordinate_store_micros
                .fetch_add(cost.coordinate_store_nanos() / 1_000, Ordering::Relaxed);
            for (hist, nanos) in cell.phases.iter().zip([coordinate, wait, reduce]) {
                hist.add(nanos);
            }
        }
        for part in Part::ALL {
            let slot = Part::ALL.iter().position(|p| *p == part).unwrap_or(0);
            cell.part_micros[slot].fetch_add(cost.part_nanos(part) / 1_000, Ordering::Relaxed);
            cell.part_calls[slot].fetch_add(cost.part_calls(part), Ordering::Relaxed);
        }
        let reads = [S3Op::Get, S3Op::GetRange, S3Op::Head]
            .iter()
            .fold(0u64, |n, op| n.saturating_add(cost.requests(*op)));
        cell.store_requests.fetch_add(reads, Ordering::Relaxed);
        cell.store_bytes
            .fetch_add(cost.bytes_read(), Ordering::Relaxed);
    }

    /// The families, in the Prometheus text format.
    pub(crate) fn render(&self, out: &mut Vec<u8>) -> std::io::Result<()> {
        let help = |out: &mut Vec<u8>, name: &str, kind: &str, text: &str| {
            writeln!(out, "# HELP {name} {text}")?;
            writeln!(out, "# TYPE {name} {kind}")
        };
        let cells = || {
            KINDS.iter().enumerate().flat_map(move |(k, kind)| {
                Source::ALL
                    .iter()
                    .map(move |s| (kind.label(), s.name(), s.slot(), k))
            })
        };
        help(
            out,
            "oss_request_source_total",
            "counter",
            "Searches and gets by where their data came from: memory, store or cold_open.",
        )?;
        for (kind, source, slot, k) in cells() {
            let n = self.cells[k][slot].requests.load(Ordering::Relaxed);
            writeln!(
                out,
                "oss_request_source_total{{kind=\"{kind}\",source=\"{source}\"}} {n}"
            )?;
        }
        help(
            out,
            "oss_request_phase_seconds",
            "histogram",
            "Wall time of a request that fanned out over shards, by phase: coordinate (before \
             the fan-out), shard_wait (the fan-out) and reduce (the merge, fetch and render). A request that did not fan out is in \
             oss_request_source_total but in no phase.",
        )?;
        for (kind, source, slot, k) in cells() {
            let cell = &self.cells[k][slot];
            for (phase, hist) in PHASES.iter().zip(&cell.phases) {
                let mut running = 0u64;
                for (i, bucket) in hist.buckets.iter().enumerate() {
                    running = running.saturating_add(bucket.load(Ordering::Relaxed));
                    let le = BOUNDS_US
                        .get(i)
                        .map_or_else(|| "+Inf".to_owned(), |us| micros(*us));
                    writeln!(
                        out,
                        "oss_request_phase_seconds_bucket{{kind=\"{kind}\",source=\"{source}\",phase=\"{phase}\",le=\"{le}\"}} {running}"
                    )?;
                }
                let sum = hist.sum_micros.load(Ordering::Relaxed);
                writeln!(
                    out,
                    "oss_request_phase_seconds_sum{{kind=\"{kind}\",source=\"{source}\",phase=\"{phase}\"}} {}",
                    micros(sum)
                )?;
                writeln!(
                    out,
                    "oss_request_phase_seconds_count{{kind=\"{kind}\",source=\"{source}\",phase=\"{phase}\"}} {running}"
                )?;
            }
        }
        help(
            out,
            "oss_request_part_seconds_total",
            "counter",
            "Thread time requests spent in a part, over every thread that worked for them: store \
             (inside store calls), shard (inside a shard's query, which includes open and store behind a \
             fan-out), open (opening a shard, including waiting on another request's open) and recheck \
             (reading a descriptor again). Parts overlap, so they must not be summed.",
        )?;
        for (kind, source, slot, k) in cells() {
            let cell = &self.cells[k][slot];
            for (i, part) in ["store", "shard", "open", "recheck"].iter().enumerate() {
                let us = cell.part_micros[i].load(Ordering::Relaxed);
                writeln!(
                    out,
                    "oss_request_part_seconds_total{{kind=\"{kind}\",source=\"{source}\",part=\"{part}\"}} {}",
                    micros(us)
                )?;
            }
        }
        help(
            out,
            "oss_request_coordinate_store_seconds_total",
            "counter",
            "The part of the coordination (the time before the fan-out) spent in store calls: \
             descriptor reads, opens, recheck. Thread time summed over parallel reads, so it can exceed the \
             coordinate wall time.",
        )?;
        for (kind, source, slot, k) in cells() {
            let us = self.cells[k][slot]
                .coordinate_store_micros
                .load(Ordering::Relaxed);
            writeln!(
                out,
                "oss_request_coordinate_store_seconds_total{{kind=\"{kind}\",source=\"{source}\"}} {}",
                micros(us)
            )?;
        }
        help(
            out,
            "oss_request_part_calls_total",
            "counter",
            "How many times requests entered a part.",
        )?;
        for (kind, source, slot, k) in cells() {
            let cell = &self.cells[k][slot];
            for (i, part) in ["store", "shard", "open", "recheck"].iter().enumerate() {
                let n = cell.part_calls[i].load(Ordering::Relaxed);
                writeln!(
                    out,
                    "oss_request_part_calls_total{{kind=\"{kind}\",source=\"{source}\",part=\"{part}\"}} {n}"
                )?;
            }
        }
        help(
            out,
            "oss_request_store_reads_total",
            "counter",
            "Store GET, ranged GET and HEAD requests made for searches and gets, and the bytes they read.",
        )?;
        for (kind, source, slot, k) in cells() {
            let cell = &self.cells[k][slot];
            writeln!(
                out,
                "oss_request_store_reads_total{{kind=\"{kind}\",source=\"{source}\",what=\"requests\"}} {}",
                cell.store_requests.load(Ordering::Relaxed)
            )?;
            writeln!(
                out,
                "oss_request_store_reads_total{{kind=\"{kind}\",source=\"{source}\",what=\"bytes\"}} {}",
                cell.store_bytes.load(Ordering::Relaxed)
            )?;
        }
        Ok(())
    }
}

/// `1234567` microseconds as `1.234567` seconds.
fn micros(us: u64) -> String {
    // ALLOC: one short number a sample.
    format!(
        "{}.{:06}",
        us.checked_div(1_000_000).unwrap_or(0),
        us.checked_rem(1_000_000).unwrap_or(0)
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use oss_blob::cost;

    use super::*;

    fn sleepy_search(open: bool, store: bool) -> Arc<RequestCost> {
        let tally = RequestCost::new();
        let _g = cost::enter(Some(Arc::clone(&tally)));
        std::thread::sleep(Duration::from_millis(2));
        {
            let _fan = cost::fan_out();
            std::thread::sleep(Duration::from_millis(3));
            if open {
                drop(cost::timed(Part::Open));
            }
        }
        if store {
            let _t = cost::timed(Part::Store);
            std::thread::sleep(Duration::from_millis(1));
        }
        tally
    }

    fn line(text: &str, prefix: &str) -> u64 {
        text.lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix}\n{text}"))
            .rsplit(' ')
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn the_series_count_is_fixed() {
        let lines = |b: &Breakdown| {
            let mut out = Vec::new();
            b.render(&mut out).unwrap();
            out.iter().filter(|c| **c == b'\n').count()
        };
        let b = Breakdown::default();
        let empty = lines(&b);
        for _ in 0..3 {
            b.record(Kind::Search, &sleepy_search(true, true));
        }
        assert_eq!(lines(&b), empty);
        assert!(empty < 400, "{empty}");
    }

    #[test]
    fn a_request_is_counted_by_the_furthest_source_it_reached() {
        let b = Breakdown::default();
        b.record(Kind::Search, &sleepy_search(false, false));
        b.record(Kind::Search, &sleepy_search(false, false));
        b.record(Kind::Search, &sleepy_search(true, false));
        b.record(Kind::Get, &sleepy_search(false, false));
        // Another kind is not followed.
        b.record(Kind::Bulk, &sleepy_search(false, false));
        let mut out = Vec::new();
        b.render(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        for (series, n) in [
            (
                "oss_request_source_total{kind=\"search\",source=\"memory\"}",
                2,
            ),
            (
                "oss_request_source_total{kind=\"search\",source=\"cold_open\"}",
                1,
            ),
            (
                "oss_request_source_total{kind=\"search\",source=\"store\"}",
                0,
            ),
            (
                "oss_request_source_total{kind=\"get\",source=\"memory\"}",
                1,
            ),
        ] {
            assert_eq!(line(&text, series), n, "{series}");
        }
    }

    #[test]
    fn the_phases_add_up_to_what_the_request_took() {
        let b = Breakdown::default();
        b.record(Kind::Search, &sleepy_search(false, false));
        let mut out = Vec::new();
        b.render(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let sum = |phase: &str| {
            let prefix = format!(
                "oss_request_phase_seconds_sum{{kind=\"search\",source=\"memory\",phase=\"{phase}\"}} "
            );
            let l = text.lines().find(|l| l.starts_with(&prefix)).unwrap();
            l[prefix.len()..].replace('.', "").parse::<u64>().unwrap()
        };
        // 2 ms before the fan-out, 3 ms in it, little after.
        assert!(sum("coordinate") >= 2_000, "{text}");
        assert!(sum("shard_wait") >= 3_000, "{text}");
        assert!(sum("reduce") < 1_000_000, "{text}");
        // Every phase saw the one request that fanned out; the buckets are cumulative.
        assert_eq!(
            line(
                &text,
                "oss_request_phase_seconds_count{kind=\"search\",source=\"memory\",phase=\"reduce\"}"
            ),
            1
        );
        assert_eq!(
            line(
                &text,
                "oss_request_phase_seconds_bucket{kind=\"search\",source=\"memory\",phase=\"reduce\",le=\"+Inf\"}"
            ),
            1
        );
    }

    #[test]
    fn a_get_that_never_fanned_out_has_no_phases_but_has_its_parts() {
        let b = Breakdown::default();
        let tally = RequestCost::new();
        {
            let _g = cost::enter(Some(Arc::clone(&tally)));
            let _t = cost::timed(Part::Store);
            std::thread::sleep(Duration::from_millis(1));
        }
        b.record(Kind::Get, &tally);
        let mut out = Vec::new();
        b.render(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            line(
                &text,
                "oss_request_phase_seconds_count{kind=\"get\",source=\"memory\",phase=\"coordinate\"}"
            ),
            0
        );
        assert_eq!(
            line(
                &text,
                "oss_request_part_calls_total{kind=\"get\",source=\"memory\",part=\"store\"}"
            ),
            1
        );
    }
}
