//! Joining records to windows: the youngest that takes them, splitting
//! across new ones where they would carry one past its bounds.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use oss_format::{ShardKey, WalRecord};

use super::{CommitError, CommitterConfig, Inner, NodeLogCommitter};
use crate::log::window::{Counted, Latch, Window};

impl NodeLogCommitter {
    /// Adds a shard's records to the youngest window, splitting them across
    /// new windows, in order, where they would carry one past its bounds.
    /// Returns the windows they joined, oldest first.
    pub(super) fn join_all(
        &self,
        inner: &mut Inner,
        shard: &ShardKey,
        term: i64,
        records: Vec<Counted>,
    ) -> Vec<Arc<Latch>> {
        let (max_bytes, max_records) = (self.config.max_bytes, self.config.max_records);
        // ALLOC: one entry a window joined, usually one.
        let mut joined: Vec<Arc<Latch>> = Vec::with_capacity(1);
        let mut rest = records.into_iter().peekable();
        // Set when the open window took none of what is left, so the next
        // pass opens a window of its own and every pass takes a record.
        let mut fresh = false;
        while rest.peek().is_some() {
            let mut last = if fresh {
                None
            } else {
                inner
                    .windows
                    .back_mut()
                    .filter(|w| !w.full(max_bytes, max_records))
            };
            let (room_bytes, room_records) = last.as_ref().map_or((max_bytes, max_records), |w| {
                (
                    max_bytes.saturating_sub(w.bytes),
                    max_records.saturating_sub(w.records),
                )
            });
            // ALLOC: the records joining one window, moved in, bounded by its record limit.
            let (mut bytes, mut taken) = (0u64, Vec::new());
            while let Some(next) = rest.peek() {
                if taken.is_empty() {
                    if let Some(w) = last.as_deref_mut().filter(|_| next.content > room_bytes) {
                        // Does not fit what is left of a window others
                        // joined (an open window always holds records): it
                        // starts the next one.
                        w.close_early = true;
                        break;
                    }
                } else if u64::try_from(taken.len()).unwrap_or(u64::MAX) >= room_records
                    || bytes.saturating_add(next.content) > room_bytes
                {
                    break;
                }
                bytes = bytes.saturating_add(next.content);
                if let Some(record) = rest.next() {
                    // ALLOC: the records joining this window, moved, not copied.
                    taken.push(record);
                }
            }
            if taken.is_empty() {
                // The open window was closed for it; the next pass opens one.
                fresh = true;
                self.changed.notify_all();
                continue;
            }
            let Some(window) = self.join(inner, shard, term, taken, fresh) else {
                break;
            };
            fresh = false;
            if rest.peek().is_some() {
                // More of this shard's records follow: this window is as
                // full as it gets.
                window.close_early = true;
                self.changed.notify_all();
            }
            let latch = Arc::clone(&window.latch);
            if joined.last().is_none_or(|l| !Arc::ptr_eq(l, &latch)) {
                joined.push(latch);
            }
        }
        joined
    }

    /// Adds to the youngest window that takes them, or opens one; `fresh`
    /// always opens one.
    fn join<'i>(
        &self,
        inner: &'i mut Inner,
        shard: &ShardKey,
        term: i64,
        records: Vec<Counted>,
        fresh: bool,
    ) -> Option<&'i mut Window> {
        let (max_bytes, max_records) = (self.config.max_bytes, self.config.max_records);
        if fresh
            || inner
                .windows
                .back()
                .is_none_or(|w| w.full(max_bytes, max_records))
        {
            let now = Instant::now();
            let config = self.window_config();
            let mut closes_at = paced_close(&config, now, inner.last_flush_started);
            if self.idle_flush.load(Ordering::Relaxed) {
                // Paced by the last blob: a record finding the log quiet for
                // a whole window goes at once.
                let paced = inner
                    .last_flush_started
                    .and_then(|t| t.checked_add(config.window))
                    .map_or(now, |t| t.max(now));
                closes_at = closes_at.min(paced);
            }
            inner.windows.push_back(Window::new(closes_at));
        }
        let window = inner.windows.back_mut()?;
        window.add(shard, term, records);
        if window.full(max_bytes, max_records) {
            // Whoever lingers on it can write it now.
            self.changed.notify_all();
        }
        Some(window)
    }
}

/// When a window opened at `now` closes: `window` after it, or later, up to
/// `max_window`, when the last log PUT began less than `put_interval` ago,
/// so a busy node's log PUTs stay under the rate that interval names while a
/// node writing lightly keeps the short window.
pub(super) fn paced_close(
    config: &CommitterConfig,
    now: Instant,
    last_started: Option<Instant>,
) -> Instant {
    let base = now.checked_add(config.window).unwrap_or(now);
    let (Some(last), false) = (last_started, config.put_interval.is_zero()) else {
        return base;
    };
    let ceiling = now.checked_add(config.max_window).unwrap_or(base);
    let paced = last.checked_add(config.put_interval).unwrap_or(base);
    base.max(paced.min(ceiling))
}

/// Encodes each record once, with the bytes of id and source a window
/// counts for it (the Java's `contentBytes`).
pub(super) fn encode_all(records: &[WalRecord<'_>]) -> Result<Vec<Counted>, CommitError> {
    records
        .iter()
        .map(|r| {
            Ok(Counted {
                record: r.encode().map_err(CommitError::Encode)?,
                content: u64::try_from(r.id().len().saturating_add(r.source().len()))
                    .unwrap_or(u64::MAX),
            })
        })
        // ALLOC: one encoded record a record given, which the caller holds already.
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn config(put_interval: u64) -> CommitterConfig {
        CommitterConfig {
            window: ms(100),
            max_window: ms(250),
            put_interval: ms(put_interval),
            ..CommitterConfig::default()
        }
    }

    #[test]
    fn without_a_budget_every_window_is_the_short_one() {
        let now = Instant::now();
        assert_eq!(paced_close(&config(0), now, Some(now)), now + ms(100));
        assert_eq!(paced_close(&config(0), now, None), now + ms(100));
    }

    #[test]
    fn a_node_writing_lightly_keeps_the_short_window() {
        let now = Instant::now();
        // The last PUT began a second ago, past a 200 ms interval.
        assert_eq!(
            paced_close(&config(200), now + ms(1_000), Some(now)),
            now + ms(1_100)
        );
        assert_eq!(
            paced_close(&config(200), now, None),
            now + ms(100),
            "the first window"
        );
    }

    #[test]
    fn a_busy_node_lengthens_the_window_to_the_interval() {
        let now = Instant::now();
        // The last PUT began 50 ms ago: the next may start 150 ms from now,
        // which is past the 100 ms window and within 250 ms.
        assert_eq!(
            paced_close(&config(200), now + ms(50), Some(now)),
            now + ms(200)
        );
    }

    #[test]
    fn the_window_never_passes_the_maximum_or_drops_below_the_minimum() {
        let now = Instant::now();
        // An interval of a second would ask 1 s; the cap is 250 ms.
        assert_eq!(paced_close(&config(1_000), now, Some(now)), now + ms(250));
        // A 10 ms interval is under the 100 ms window.
        assert_eq!(paced_close(&config(10), now, Some(now)), now + ms(100));
    }
}
