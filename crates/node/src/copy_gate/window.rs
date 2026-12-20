//! How long a writer waits for one holder: the round's timeout, plus the
//! time the holder's pace takes to copy the bytes it is sent, capped
//! (docs/specs/ebs-confirm-timeout).

use std::time::{Duration, Instant};

use oss_blob::copy::BULK_FLOOR_PARTS;
use oss_transport::actions::copy_confirm::CopyFile;

use crate::copies_setting::MAX_CONFIRM_TIMEOUT_MILLIS;

/// The longest any holder is waited for, from the start of a commit's
/// asks: the timeout setting's own maximum, which the drain's barrier
/// waits out.
pub const CAP: Duration = Duration::from_millis(MAX_CONFIRM_TIMEOUT_MILLIS.unsigned_abs());

/// One commit's deadlines.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    /// The round's own deadline: the timeout, also the longest a call
    /// waits for a slot.
    pub(crate) round: Instant,
    /// The latest any holder's deadline may reach.
    pub(crate) hard: Instant,
    /// The holders' pace in bytes a second; 0 is unpaced and extends
    /// nothing.
    pub(crate) rate: u64,
    /// A drain's or a repair's ask, sent with the bulk mark.
    pub(crate) bulk: bool,
}

impl Window {
    /// The deadlines of asks starting at `started`: the round after
    /// `timeout`, the hard one after `most`, never before the round's.
    pub(crate) fn new(started: Instant, timeout: Duration, most: Duration, rate: u64) -> Self {
        let round = started.checked_add(timeout).unwrap_or(started);
        let hard = started.checked_add(most).unwrap_or(started).max(round);
        Self {
            round,
            hard,
            rate,
            bulk: false,
        }
    }

    /// `self` for a drain's or a repair's ask, whose bytes the holder may
    /// move at only its bulk floor while writers' copies run: a quarter of
    /// the pace (docs/specs/ebs-recopy-time).
    pub(crate) fn bulk(self) -> Self {
        let rate = match self.rate {
            0 => 0,
            rate => rate.checked_div(BULK_FLOOR_PARTS).unwrap_or(0).max(1),
        };
        Self {
            bulk: true,
            rate,
            ..self
        }
    }

    /// The deadline of a holder sent `files`: the round's, plus the
    /// files' bytes at the pace, at most the hard deadline.
    pub(crate) fn for_files(&self, files: &[CopyFile]) -> Instant {
        let bytes = files
            .iter()
            .fold(0_u64, |sum, file| sum.saturating_add(file.len));
        self.for_bytes(bytes)
    }

    /// The deadline of a holder sent `bytes`.
    pub(crate) fn for_bytes(&self, bytes: u64) -> Instant {
        if self.rate == 0 {
            return self.round;
        }
        let micros = u128::from(bytes)
            .saturating_mul(1_000_000)
            .checked_div(u128::from(self.rate))
            .unwrap_or(0);
        let extra = Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX));
        self.round
            .checked_add(extra)
            .unwrap_or(self.hard)
            .min(self.hard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn a_holder_waits_the_timeout_plus_its_bytes_at_the_pace_within_the_cap() {
        let at = Instant::now();
        let window = Window::new(at, Duration::from_secs(10), CAP, 128 * MIB);
        assert_eq!(window.for_bytes(0), at + Duration::from_secs(10));
        assert_eq!(window.for_bytes(128 * MIB), at + Duration::from_secs(11));
        assert_eq!(window.for_bytes(1280 * MIB), at + Duration::from_secs(20));
        assert_eq!(window.for_bytes(u64::MAX), at + CAP, "capped");
        let files = [
            CopyFile {
                key: "k".to_owned(),
                offset: 0,
                len: 64 * MIB,
            },
            CopyFile {
                key: "l".to_owned(),
                offset: 0,
                len: 192 * MIB,
            },
        ];
        assert_eq!(window.for_files(&files), at + Duration::from_secs(12));
        let short = Window::new(
            at,
            Duration::from_secs(10),
            Duration::from_secs(15),
            128 * MIB,
        );
        assert_eq!(
            short.for_bytes(1280 * MIB),
            at + Duration::from_secs(15),
            "budget"
        );
    }

    #[test]
    fn unpaced_holders_get_the_timeout_alone_and_the_hard_deadline_is_never_short() {
        let at = Instant::now();
        let unpaced = Window::new(at, Duration::from_secs(10), CAP, 0);
        assert_eq!(unpaced.for_bytes(u64::MAX), at + Duration::from_secs(10));
        let small = Window::new(at, Duration::from_secs(10), Duration::from_secs(1), MIB);
        assert_eq!(small.for_bytes(10 * MIB), at + Duration::from_secs(10));
    }

    // docs/specs/ebs-recopy-time
    #[test]
    fn a_bulk_ask_is_waited_for_at_the_bulk_floor() {
        let at = Instant::now();
        let bulk = Window::new(at, Duration::from_secs(10), CAP, 128 * MIB).bulk();
        assert!(bulk.bulk);
        assert_eq!(bulk.for_bytes(32 * MIB), at + Duration::from_secs(11));
        let unpaced = Window::new(at, Duration::from_secs(10), CAP, 0).bulk();
        assert_eq!(unpaced.for_bytes(u64::MAX), at + Duration::from_secs(10));
        let slow = Window::new(at, Duration::from_secs(10), CAP, 3).bulk();
        assert_eq!(slow.rate, 1, "a slow pace stays paced");
    }

    #[test]
    fn the_cap_is_the_timeout_settings_maximum() {
        let setting = crate::copies_setting::CONFIRM_TIMEOUT_MILLIS;
        let most = i64::try_from(CAP.as_millis()).expect("millis");
        assert_eq!(setting.parse(&most.to_string()).ok(), Some(most));
        assert!(setting.parse(&(most + 1).to_string()).is_err());
    }
}
